// Sonic
//
// Fast, lightweight and schema-less ingest backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

#[cfg(feature = "sync")]
use crate::channel::ChannelResult;
use crate::channel::{ChannelMode, SonicChannel};
use crate::logging::*;
use crate::util::errors::io_error_invalid_data;
use crate::util::{impl_channel_structs, impl_fns, make_command};
use crate::{AUTO_NEWLINE, options};

// NOTE: Shorter type aliases.
use self::IngestMode as Mode;
pub use self::IngestModeDiscriminant as Discriminant;

impl_channel_structs!(Ingest("ingest"):
    SonicChannelIngest / SonicChannelIngestBlocking / SonicChannelIngestAsync
);

enum IngestMode {}

/// Disciminants for all possible Sonic messages (response lines) when in
/// Ingest mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IngestModeDiscriminant {
    Pong,
    Ok,
    Result,
    Ended,
}

impl crate::channel::Discriminant for IngestModeDiscriminant {}

impl ChannelMode for IngestMode {
    type Discriminant = IngestModeDiscriminant;

    fn name() -> &'static str {
        "ingest"
    }

    fn parse<'a>(
        discriminant: &'a str,
        rest: &'a str,
    ) -> std::io::Result<(Self::Discriminant, &'a str)> {
        match discriminant {
            "PONG" => Ok((Discriminant::Pong, rest)),
            "OK" => Ok((Discriminant::Ok, rest)),
            "RESULT" => Ok((Discriminant::Result, rest)),
            "ENDED" => Ok((Discriminant::Ended, rest)),
            "ERR" => Err(std::io::Error::other(rest)),
            s => Err(io_error_invalid_data(format!(
                "Unknown line discriminant: {s:?}"
            ))),
        }
    }
}

// MARK: PUSH

pub trait PushOption: std::fmt::Display + Sync {}

impl<'a> PushOption for options::Lang<'a> {}

#[cfg(feature = "experimental-api")]
impl PushOption for options::New {}

#[cfg(feature = "experimental-api")]
impl PushOption for options::Capacity {}

#[cfg(feature = "experimental-api")]
impl PushOption for options::NoIndex {}

#[cfg(feature = "experimental-api")]
impl PushOption for options::Timestamp {}

impl_fns!(
    #[doc = "Time complexity: O(1)."]
    #[inline]
    pub fn push(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
        object: impl AsRef<str>,
        text: impl AsRef<str>,
    ) -> std::io::Result<()> {
        self.push_with_options(collection, bucket, object, text, &[])
    }
);

#[derive(Debug)]
pub struct PipeliningOptions {
    pub pipeline_size: PipelineSize,
    pub no_fail_fast: bool,
}

#[derive(Debug)]
pub enum PipelineSize {
    /// Always keep a fixed number of in-flight commands.
    Commands(usize),

    /// Always keep at least the given byte quantity in-flight (will effectively
    /// be a little above that value, up to the size of a command).
    Bytes(u64),
    // /// Calculates in-flight time with a ping, then computes a good byte
    // /// capacity based on Sonic’s internal buffer size.
    // Auto
}

impl Default for PipeliningOptions {
    fn default() -> Self {
        Self {
            pipeline_size: PipelineSize::Commands(10),
            no_fail_fast: false,
        }
    }
}

impl self::LowLevelChannel {
    fn pipeline<Item, ItemId: std::fmt::Debug, CallbackPayload, T>(
        &mut self,
        mut items: impl Iterator<Item = Item>,
        pipelining_options: PipeliningOptions,
        action: impl Fn(&Self, Item) -> (ChannelResult<T>, ItemId, CallbackPayload) + Copy,
        mut callback: impl FnMut(ItemId, T, CallbackPayload) -> Result<(), Box<dyn std::error::Error>>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::collections::VecDeque;

        fn fill_pipeline<It: Iterator, ItemId: std::fmt::Debug, P, T>(
            pipelining_options: &PipeliningOptions,
            items: &mut It,
            cmd_buffer: &mut VecDeque<(ItemId, u64, oneshot::Receiver<T>, P)>,
            in_flight_bytes: &mut u64,
            channel: &self::LowLevelChannel,
            action: impl Fn(&self::LowLevelChannel, It::Item) -> (ChannelResult<T>, ItemId, P),
        ) -> Result<(), Box<dyn std::error::Error>> {
            // Make sure we queue at least one command, otherwise we end up
            // not pipelining at all…
            let mut ran_once = false;

            // FIX: Don’t exit if the command buffer is empty, as otherwise the
            //   loop that calls `fill_pipeline` might never get ran again,
            //   resulting in some commands never getting executed. Such
            //   scenario could happen when pipeline size is specified in bytes.
            while cmd_buffer.is_empty()
                || match pipelining_options.pipeline_size {
                    PipelineSize::Commands(target) => cmd_buffer.len() < target,
                    PipelineSize::Bytes(target) => *in_flight_bytes < target,
                }
            {
                // Stop if we’ve already started receiving answers
                // (we’ll continue filling after processing the response).
                if ran_once && cmd_buffer.front().is_some_and(|val| val.2.has_message()) {
                    // log_warn!("Received an answer at {in_flight_bytes}B");
                    break;
                };

                let Some(item) = items.next() else {
                    break;
                };

                let (send_res, item_id, callback_payload) = action(channel, item);

                let cmd_len = channel.inner.last_command_len.get() as u64;

                *in_flight_bytes = in_flight_bytes.saturating_add(cmd_len);

                let receiver = match send_res {
                    Ok(receiver) => receiver,
                    Err(error) if pipelining_options.no_fail_fast => {
                        log_warn!("Error pipelining {item_id:?}: {error}");
                        continue;
                    }
                    Err(error) => return Err(Box::new(error)),
                };

                cmd_buffer.push_back((item_id, cmd_len, receiver, callback_payload));

                ran_once = true;
            }

            Ok(())
        }

        // Enable command length register as we’ll need to read it.
        let initial_register = std::mem::replace(
            &mut self.inner.last_command_len,
            crate::channel::LastCommandLenRegister::enabled(),
        );

        let mut cmd_buffer = match pipelining_options.pipeline_size {
            PipelineSize::Commands(limit) => VecDeque::with_capacity(limit),
            PipelineSize::Bytes(_) => VecDeque::with_capacity(1),
        };

        let mut in_flight_bytes: u64 = 0;

        // Queue initial commands.
        fill_pipeline(
            &pipelining_options,
            &mut items,
            &mut cmd_buffer,
            &mut in_flight_bytes,
            self,
            action,
        )?;

        // PERF: Read value once as it’s behind a lock.
        let recv_timeout = self.recv_timeout();

        while let Some((recv_item_id, recv_cmd_len, receiver, callback_payload)) =
            cmd_buffer.pop_front()
        {
            // Queue more commands.
            fill_pipeline(
                &pipelining_options,
                &mut items,
                &mut cmd_buffer,
                &mut in_flight_bytes,
                self,
                action,
            )?;

            // NOTE: This works for non-identified operations (e.g. `PUSH`) as
            //   Sonic guarantees that responses will come in the same order as
            //   requests were received.
            let recv_res = receiver.recv_timeout(recv_timeout);

            in_flight_bytes = in_flight_bytes.saturating_sub(recv_cmd_len);

            let cmd_res = match recv_res {
                Ok(cmd_res) => cmd_res,
                Err(error) if pipelining_options.no_fail_fast => {
                    log_warn!("Recv timeout: {error}");
                    continue;
                }
                Err(error) => return Err(Box::new(error)),
            };

            callback(recv_item_id, cmd_res, callback_payload)?;
        }

        // Reset command length register.
        self.inner.last_command_len = initial_register;

        Ok(())
    }
}

#[cfg(feature = "sync")]
impl self::BlockingChannel {
    pub fn pipeline<Item, ItemId: std::fmt::Debug, CallbackPayload, T>(
        &mut self,
        items: impl Iterator<Item = Item>,
        pipelining_options: PipeliningOptions,
        action: impl Fn(&self::LowLevelChannel, Item) -> (ChannelResult<T>, ItemId, CallbackPayload)
        + Copy,
        callback: impl FnMut(ItemId, T, CallbackPayload) -> Result<(), Box<dyn std::error::Error>>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.inner
            .pipeline(items, pipelining_options, action, callback)
    }
}

impl self::LowLevelChannel {
    fn push_with_options_inner(
        &self,
        id1: impl AsRef<str>,
        id2: impl AsRef<str>,
        id3: impl AsRef<str>,
        text: impl AsRef<str>,
        options: &[&dyn PushOption],
    ) -> ChannelResult<std::io::Result<()>> {
        #[cfg(feature = "experimental-api")]
        {
            if self.channel_info().caps.contains("push-multipart") {
                // TODO(perf): Filter out unnecessary options in intermediate commands? Like `NEW`?
                let mut intermediate_options: Vec<String> = Vec::with_capacity(options.len() + 2);
                intermediate_options.extend(options.iter().map(|opt| opt.to_string()));
                intermediate_options.push(options::Incomplete.to_string());

                if self.channel_info().caps.contains("push-capacity") {
                    intermediate_options.push(options::Capacity(text.as_ref().len()).to_string());
                }

                let placeholder = "";

                return self.inner.send_buffered_complex(
                    make_command!("PUSH {} {} {}", id1, id2, id3; text: text + AUTO_NEWLINE; options: options),
                    make_command!("PUSH {} {} {}", id1, id2, id3; text: placeholder + AUTO_NEWLINE; options: intermediate_options),
                    Discriminant::Ok,
                    |_acc, _data| Ok(())
                );
            }
        }

        self.inner.send_buffered(
            make_command!("PUSH {} {} {}", id1, id2, id3; text: text + AUTO_NEWLINE; options: options),
            Discriminant::Ok,
            |_acc, _data| Ok(())
        )
    }
}

impl_fns!(
    #[doc = "Time complexity: O(1)."]
    #[inline]
    pub fn push_with_options<'a>(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
        object: impl AsRef<str>,
        text: impl AsRef<str>,
        options: &[&'a dyn PushOption],
    ) -> std::io::Result<()> {
        self.push_with_options_inner(collection, bucket, object, text, options)
    }
);

impl_fns!(
    #[doc = "Time complexity: O(1)."]
    #[inline]
    pub fn pushf(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
        object: impl AsRef<str>,
        fragment: impl AsRef<str>,
        text: impl AsRef<str>,
    ) -> std::io::Result<()> {
        let id3 = format!("{} {}", object.as_ref(), fragment.as_ref());
        self.push_with_options(collection, bucket, id3, text, &[])
    }
);

impl_fns!(
    #[doc = "Time complexity: O(1)."]
    #[inline]
    pub fn pushf_with_options<'a>(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
        object: impl AsRef<str>,
        fragment: impl AsRef<str>,
        text: impl AsRef<str>,
        options: &[&'a dyn PushOption],
    ) -> std::io::Result<()> {
        let id3 = format!("{} {}", object.as_ref(), fragment.as_ref());
        self.push_with_options_inner(collection, bucket, id3, text, options)
    }
);

// MARK: POP

impl_fns!(
    #[cfg(feature = "v1")]
    #[doc = "Time complexity: O(1)."]
    pub fn pop(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
        object: impl AsRef<str>,
        text: impl AsRef<str>,
    ) -> std::io::Result<usize> {
        self.inner.send_buffered(
            make_command!(
                "POP {} {} {}",
                collection,
                bucket,
                object;
                text: text
            ),
            Discriminant::Result,
            |acc, data| {
                data.parse::<usize>()
                    .map(|n| acc + n)
                    .map_err(io_error_invalid_data)
            },
        )
    }
);

// MARK: COUNT*

impl_fns!(
    #[doc = "Count buckets in collection."]
    #[doc = "\n\nTime complexity: O(1)."]
    pub fn countc(&self, collection: impl AsRef<str>) -> std::io::Result<usize> {
        self.inner.send(
            make_command!("COUNTC {}", collection),
            Discriminant::Result,
            |data| data.parse().map_err(io_error_invalid_data),
        )
    }
);

impl_fns!(
    #[doc = "Count objects in bucket."]
    #[doc = "\n\nTime complexity: O(1)."]
    pub fn countb(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
    ) -> std::io::Result<usize> {
        self.inner.send(
            make_command!("COUNTB {} {}", collection, bucket),
            Discriminant::Result,
            |data| data.parse().map_err(io_error_invalid_data),
        )
    }
);

impl_fns!(
    #[doc = "Count terms in object."]
    #[doc = "\n\nTime complexity: O(1)."]
    pub fn counto(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
        object: impl AsRef<str>,
    ) -> std::io::Result<usize> {
        self.inner.send(
            make_command!("COUNTO {} {} {}", collection, bucket, object),
            Discriminant::Result,
            |data| data.parse().map_err(io_error_invalid_data),
        )
    }
);

impl_fns!(
    #[doc = "Count terms in bucket."]
    #[doc = "\n\nTime complexity: O(1)."]
    pub fn legacy_countb(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
    ) -> std::io::Result<usize> {
        self.inner.send(
            make_command!("COUNT {} {}", collection, bucket),
            Discriminant::Result,
            |data| data.parse().map_err(io_error_invalid_data),
        )
    }
);

// MARK: FLUSH*

impl_fns!(
    #[doc = "Time complexity: O(1)."]
    pub fn flushc(&self, collection: impl AsRef<str>) -> std::io::Result<usize> {
        self.inner.send(
            make_command!("FLUSHC {}", collection),
            Discriminant::Result,
            |data| data.parse().map_err(io_error_invalid_data),
        )
    }
);

impl_fns!(
    #[doc = "Time complexity: O(N) where N is the number of bucket objects."]
    pub fn flushb(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
    ) -> std::io::Result<usize> {
        self.inner.send(
            make_command!("FLUSHB {} {}", collection, bucket),
            Discriminant::Result,
            |data| data.parse().map_err(io_error_invalid_data),
        )
    }
);

impl_fns!(
    #[doc = "Time complexity: O(1)."]
    pub fn flusho(
        &self,
        collection: impl AsRef<str>,
        bucket: impl AsRef<str>,
        object: impl AsRef<str>,
    ) -> std::io::Result<usize> {
        self.inner.send(
            make_command!("FLUSHO {} {} {}", collection, bucket, object),
            Discriminant::Result,
            |data| data.parse().map_err(io_error_invalid_data),
        )
    }
);

// MARK: PING

impl_fns!(
    #[doc = "Time complexity: O(1)."]
    pub fn ping(&self) -> std::io::Result<()> {
        self.inner
            .send(make_command!("PING"), Discriminant::Pong, |_data| Ok(()))
    }
);

// MARK: QUIT

impl_fns!(
    #[doc = "Time complexity: O(1)."]
    pub fn quit(&mut self) -> std::io::Result<()> {
        let res = (self.inner).send(make_command!("QUIT"), Discriminant::Ended, |_data| Ok(()));

        // NOTE: We mark closed even though the call should fail, because
        //   `Drop` would do the same anyway.
        self.inner.mark_closed();

        res
    }
);

// MARK: Raw

impl_fns!(
    #[doc = "Send a raw command."]
    pub fn send<T>(
        &self,
        command: crate::Command,
        discriminant: self::Discriminant,
        parse: impl Fn(&str) -> std::io::Result<T> + Send + 'static,
    ) -> std::io::Result<T> {
        self.inner.send(command, discriminant, parse)
    }
    where T: Send + 'static,
);
