// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2019, Valerian Saliou <valerian@valeriansaliou.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::io::Write;
use std::net::TcpStream;
use std::str;
use std::time::Instant;

use sonic::Executor;
use sonic::config::{NormalizationConfig, SearchConfig, StopwordsConfig, TokenizationConfig};

use super::command::{
    COMMANDS_MODE_CONTROL, COMMANDS_MODE_INGEST, COMMANDS_MODE_SEARCH, ChannelCommandBase,
    ChannelCommandControl, ChannelCommandError, ChannelCommandIngest, ChannelCommandResponse,
    ChannelCommandResponseArgs, ChannelCommandSearch,
};
use super::listen::CHANNEL_AVAILABLE;
use super::statistics::*;
use crate::LINE_FEED;

pub struct ChannelMessage;

pub struct ChannelMessageModeSearch<'this> {
    pub executor: &'this Executor,
    pub search_config: &'this SearchConfig,
    pub normalization_config: &'this NormalizationConfig,
    pub tokenization_config: &'this TokenizationConfig,
    pub stopwords_config: &'this StopwordsConfig,
}
pub struct ChannelMessageModeIngest<'this> {
    pub executor: &'this mut Executor,
    pub normalization_config: &'this NormalizationConfig,
    pub tokenization_config: &'this TokenizationConfig,
    pub stopwords_config: &'this StopwordsConfig,
}
pub struct ChannelMessageModeControl<'this> {
    pub executor: &'this Executor,
}

const COMMAND_ELAPSED_MILLIS_SLOW_WARN: u128 = 50;

#[derive(PartialEq)]
pub enum ChannelMessageResult {
    Continue,
    Close,
}

pub trait ChannelMessageMode {
    fn handle(&mut self, message: &str)
    -> Result<Vec<ChannelCommandResponse>, ChannelCommandError>;

    fn on(&mut self, stream: &TcpStream, message_slice: &[u8]) -> ChannelMessageResult {
        let message = str::from_utf8(message_slice).unwrap_or("");

        tracing::trace!("Got channel message: {message}");

        let command_start = Instant::now();

        let mut result = ChannelMessageResult::Continue;

        // Process response for issued command
        #[allow(clippy::needless_late_init)]
        let response_args_groups: Vec<ChannelCommandResponseArgs>;

        if !(*CHANNEL_AVAILABLE.read().unwrap()) {
            // Server going down, reject command
            response_args_groups =
                vec![ChannelCommandResponse::Err(ChannelCommandError::ShuttingDown).to_args()];
        } else {
            // Handle response arguments to issued command
            response_args_groups = match self.handle(message) {
                Ok(resp_groups) => resp_groups
                    .iter()
                    .map(|resp| match resp {
                        ChannelCommandResponse::Ok
                        | ChannelCommandResponse::Pong
                        | ChannelCommandResponse::Pending(_)
                        | ChannelCommandResponse::Result(_)
                        | ChannelCommandResponse::Event(_, _, _)
                        | ChannelCommandResponse::Void
                        | ChannelCommandResponse::Err(_) => resp.to_args(),
                        ChannelCommandResponse::Ended(_) => {
                            result = ChannelMessageResult::Close;
                            resp.to_args()
                        }
                    })
                    .collect(),
                Err(reason) => vec![ChannelCommandResponse::Err(reason).to_args()],
            };
        }

        // Serve response messages on socket
        for response_args in response_args_groups {
            if !response_args.0.is_empty() {
                if let Some(ref values) = response_args.1 {
                    let values_string = values.join(" ");

                    #[inline]
                    fn write_value(mut stream: &TcpStream, verb: &str, value: &str) {
                        // PERF: Write to a temporary buffer to call `stream.write_all` once.
                        //   `write!("{} {}{}")` results in 3 syscalls, making this 3 times
                        //   longer (+ stalls, etc.).
                        let mut buf =
                            Vec::with_capacity(verb.len() + 1 + value.len() + LINE_FEED.len());
                        buf.extend_from_slice(verb.as_bytes());
                        buf.push(b' ');
                        buf.extend_from_slice(value.as_bytes());
                        buf.extend_from_slice(LINE_FEED.as_bytes());
                        stream.write_all(&buf).expect("write failed");
                    }
                    write_value(stream, response_args.0, &values_string);

                    tracing::trace!(
                        "Wrote response with values: {} ({})",
                        response_args.0,
                        values_string
                    );
                } else {
                    #[inline]
                    fn write_verb(mut stream: &TcpStream, verb: &str) {
                        // PERF: Write to a temporary buffer to call `stream.write_all` once.
                        //   `write!("{} {}")` results in 2 syscalls, making this 2 times
                        //   longer (+ stalls, etc.).
                        let mut buf = Vec::with_capacity(verb.len() + LINE_FEED.len());
                        buf.extend_from_slice(verb.as_bytes());
                        buf.extend_from_slice(LINE_FEED.as_bytes());
                        stream.write_all(&buf).expect("write failed");
                    }
                    write_verb(stream, response_args.0);

                    tracing::trace!("Wrote response with no values: {}", response_args.0);
                }
            }
        }

        // Measure and log time it took to execute command
        // Notice: this is critical as to raise developer awareness on the performance bits when \
        //   altering commands-related code, or when making changes to underlying store executors.
        let command_took = command_start.elapsed();

        if command_took.as_millis() >= COMMAND_ELAPSED_MILLIS_SLOW_WARN {
            tracing::warn!(
                "Took a lot of time: {}ms to process channel message",
                command_took.as_millis(),
            );
        } else {
            tracing::trace!(
                "Took {}ms/{}us/{}ns to process channel message",
                command_took.as_millis(),
                command_took.as_micros(),
                command_took.as_nanos(),
            );
        }

        // Update command statistics
        {
            // Update performance measures
            // Notice: commands that take 0ms are not accounted for there (ie. those are usually \
            //   commands that do no work or I/O; they would make statistics less accurate)
            // Important: acquire write locks instead of read + write locks, as to prevent \
            //   deadlocks (explained here: https://github.com/valeriansaliou/sonic/pull/211)
            let command_took_millis = command_took.as_millis() as u32;

            {
                let mut worst = COMMAND_LATENCY_WORST.write().unwrap();

                if command_took_millis > *worst {
                    *worst = command_took_millis;
                }
            }

            {
                let mut best = COMMAND_LATENCY_BEST.write().unwrap();

                if command_took_millis > 0 && (*best == 0 || command_took_millis < *best) {
                    *best = command_took_millis;
                }
            }

            // Increment total commands
            *COMMANDS_TOTAL.write().unwrap() += 1;
            *COMMANDS_NEW.write().unwrap() += 1;
        }

        result
    }
}

impl ChannelMessage {
    fn extract(message: &str) -> (String, &str) {
        // Extract command name and arguments
        let (verb, rest) = match message.split_once(' ') {
            Some((verb, rest)) => (verb, rest),
            None => (message, ""),
        };

        let verb = verb.to_ascii_uppercase();

        tracing::trace!("Will dispatch search command: {verb}");

        (verb, rest)
    }
}

impl<'this> ChannelMessageMode for ChannelMessageModeSearch<'this> {
    fn handle(
        &mut self,
        message: &str,
    ) -> Result<Vec<ChannelCommandResponse>, ChannelCommandError> {
        gen_channel_message_mode_handle!(message, COMMANDS_MODE_SEARCH, self, {
            "QUERY" => ChannelCommandSearch::dispatch_query,
            "SUGGEST" => ChannelCommandSearch::dispatch_suggest,
            "LIST" => ChannelCommandSearch::dispatch_list,
            "HELP" => ChannelCommandSearch::dispatch_help,
        })
    }
}

impl<'this> ChannelMessageMode for ChannelMessageModeIngest<'this> {
    #[tracing::instrument(level = "debug", skip_all, fields(?message), err(level = "warn"))]
    fn handle(
        &mut self,
        message: &str,
    ) -> Result<Vec<ChannelCommandResponse>, ChannelCommandError> {
        gen_channel_message_mode_handle!(message, COMMANDS_MODE_INGEST, self, {
            "PUSH" => ChannelCommandIngest::dispatch_push,
            "POP" => ChannelCommandIngest::dispatch_pop,
            "COUNT" => ChannelCommandIngest::dispatch_count,
            "COUNTC" => ChannelCommandIngest::dispatch_countc,
            "COUNTB" => ChannelCommandIngest::dispatch_countb,
            "COUNTO" => ChannelCommandIngest::dispatch_counto,
            "FLUSHC" => ChannelCommandIngest::dispatch_flushc,
            "FLUSHB" => ChannelCommandIngest::dispatch_flushb,
            "FLUSHO" => ChannelCommandIngest::dispatch_flusho,
            "FLUSHF" => ChannelCommandIngest::dispatch_flushf,
            "HELP" => ChannelCommandIngest::dispatch_help,
        })
    }
}

impl<'this> ChannelMessageMode for ChannelMessageModeControl<'this> {
    fn handle(
        &mut self,
        message: &str,
    ) -> Result<Vec<ChannelCommandResponse>, ChannelCommandError> {
        gen_channel_message_mode_handle!(message, COMMANDS_MODE_CONTROL, self, {
            "TRIGGER" => ChannelCommandControl::dispatch_trigger,
            "INFO" => ChannelCommandControl::dispatch_info,
            #[cfg(feature = "experimental-api")] "INFO_RESET" => ChannelCommandControl::dispatch_info_reset,
            #[cfg(feature = "experimental-api")] "CONFIG" => ChannelCommandControl::dispatch_config,
            #[cfg(feature = "experimental-api")] "REINDEX" => ChannelCommandControl::dispatch_reindex,
            "HELP" => ChannelCommandControl::dispatch_help,
        })
    }
}

macro_rules! gen_channel_message_mode_handle {
    ($message:ident, $commands:ident, $ctx:ident, { $($(#[$meta:meta])? $external:literal => $internal:expr),+, }) => {{
        let (command, parts) = ChannelMessage::extract($message);

        tracing::Span::current().record("verb", tracing::field::display(&command));

        if command.is_empty() == true || $commands.contains(&command.as_str()) == true {
            match command.as_str() {
                "" => Ok(vec![ChannelCommandResponse::Void]),
                $(
                    $(#[$meta])? $external => $internal(parts, $ctx),
                )+
                "PING" => ChannelCommandBase::dispatch_ping(parts),
                "QUIT" => ChannelCommandBase::dispatch_quit(parts),
                _ => Ok(vec![ChannelCommandResponse::Err(
                    ChannelCommandError::InternalError,
                )]),
            }
        } else {
            tracing::warn!("Unknown command: {command:?}");
            Ok(vec![ChannelCommandResponse::Err(
                ChannelCommandError::UnknownCommand,
            )])
        }
    }};
}
use gen_channel_message_mode_handle;
