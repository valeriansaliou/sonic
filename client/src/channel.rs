// Sonic
//
// Fast, lightweight and schema-less search backend
// Copyright: 2026, Rémi Bardon <remi@remibardon.name>
// License: Mozilla Public License v2.0 (MPL v2.0)

use std::str::FromStr;
use std::sync::Arc;
use std::sync::RwLock;
use std::sync::atomic;
use std::time::Duration;

use crate::SEND_TIMEOUT;
use crate::SonicMultiplexer;
use crate::connection::PendingTask;
use crate::connection::{SonicConnection, Task};
use crate::events::{self, ChannelInfo, ServerInfo};
use crate::transport::Transport;
use crate::util::errors::io_error_invalid_data;

pub type ChannelResult<T> = std::io::Result<oneshot::Receiver<T>>;

pub(crate) trait Discriminant:
    std::fmt::Debug + Clone + Eq + std::hash::Hash + Send + 'static
{
}

pub(crate) trait ChannelMode {
    type Discriminant: Discriminant;

    fn name() -> &'static str;

    fn parse<'a>(
        discriminant: &'a str,
        rest: &'a str,
    ) -> std::io::Result<(Self::Discriminant, &'a str)>;

    fn parse_line(line: &str) -> std::io::Result<(Self::Discriminant, &str)> {
        // log_trace!("Parsing {line:?}");

        let (discriminant, rest) = match line.split_once(' ') {
            Some((discriminant, rest)) => (discriminant, rest),
            None if line.is_empty() => {
                return Err(io_error_invalid_data("Line missing discriminant"));
            }
            None => (line, &line[line.len()..]),
        };

        Self::parse(discriminant, rest)
    }
}

/// Lower level shared logic for interacting with Sonic through via the
/// Sonic Channel protocol.
///
/// This library could have exposed all functions through this single `struct`
/// but for better discoverability, better docs and separation of concern it
/// exposes wrappers (e.g. `SonicChannelIngestSync`, `SonicChannelSearchAsync`,
/// etc.).
#[allow(private_bounds, reason = "Not extensible")]
pub struct SonicChannel<Mode: ChannelMode> {
    pub server_info: ServerInfo,
    pub channel_info: ChannelInfo,
    dispatcher_tx: crossbeam_channel::Sender<Task<Mode::Discriminant>>,
    poll_waker: Arc<mio::Waker>,
    is_closed: bool,
    pub(crate) last_command_len: LastCommandLenRegister,

    /// Safety timeout when reading events from channels.
    pub(crate) recv_timeout: RwLock<Duration>,
}

#[allow(private_bounds, reason = "Not extensible")]
impl<Mode: ChannelMode + 'static> SonicChannel<Mode> {
    #[doc(alias = "new")]
    pub fn connect<T: Transport + 'static>(
        addr: impl Into<std::net::SocketAddr>,
        pass: impl AsRef<str>,
        multiplexer: &SonicMultiplexer,
    ) -> std::io::Result<Self> {
        let mut stream = T::connect(addr.into())?;

        let server_info = {
            let response = stream.read_line_sync()?;

            events::Connected::from_str(&response)?.server_info
        };

        let channel_info = {
            stream.write_with(|buf| {
                use bytes::BufMut as _;
                buf.put_slice(b"START ");
                buf.put_slice(Mode::name().as_bytes());
                buf.put_slice(b" ");
                buf.put_slice(pass.as_ref().as_bytes());
            });
            stream.flush_writes().unwrap();

            let response = stream.read_line_sync()?;

            let Some(stripped) = response.strip_prefix(&format!("STARTED {} ", Mode::name()))
            else {
                return Err(io_error_invalid_data(response));
            };

            ChannelInfo::from_str(stripped).map_err(io_error_invalid_data)?
        };

        let (conn, tx) = SonicConnection::new(stream, Mode::parse_line);
        multiplexer.attach(conn)?;

        Ok(Self {
            server_info,
            channel_info,
            dispatcher_tx: tx,
            poll_waker: Arc::clone(&multiplexer.poll_waker),
            is_closed: false,
            last_command_len: LastCommandLenRegister::Disabled,
            // This timeout has to take into account TCP packets travel time,
            // parsing and processing, hence why it’s so high. It should not
            // be reached (except on edge cases like bulk ingest compactions),
            // but it’s there as a safety precaution.
            recv_timeout: RwLock::new(Duration::from_secs(30)),
        })
    }

    /// Centralized call to `dispatcher_tx.send_timeout` so we don’t forget to
    /// udpate `last_command_len`.
    fn dispatch(
        &self,
        task: Task<Mode::Discriminant>,
    ) -> Result<(), crossbeam_channel::SendTimeoutError<Task<Mode::Discriminant>>> {
        self.last_command_len.register(&task.command);

        self.dispatcher_tx.send_timeout(task, SEND_TIMEOUT)
    }

    pub(crate) fn send<T: Send + 'static>(
        &self,
        command: Command,
        discriminant: Mode::Discriminant,
        parse: impl Fn(&str) -> std::io::Result<T> + Send + 'static,
    ) -> ChannelResult<std::io::Result<T>> {
        if command.len() > self.channel_info.max_line_size() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Command too long. Max line size: {}",
                    self.channel_info.max_line_size()
                ),
            ));
        }

        let (tx, rx) = oneshot::channel();

        self.dispatch(Task {
            command,
            discriminant,
            callback: Box::new(move |result| {
                // log_debug!("Callback");

                match result {
                    Ok((data, _)) => {
                        let send_res = tx.send(parse(data));

                        if let Err(error) = send_res {
                            // Only log an error, as this would happen if the receiver is dropped.
                            log_error!("Could not send response: {error}");
                        }
                    }

                    Err(error) => {
                        if let Err(send_error) = tx.send(Err(error)) {
                            // Only log an error, as this would happen if the receiver is dropped.
                            log_error!("Could not send response: {send_error}");
                        }
                    }
                }
            }),
        })
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::BrokenPipe, error.to_string()))?;
        self.poll_waker.wake()?;

        Ok(rx)
    }

    /// Sends a command asynchronous at the protocol level (e.g. using the
    /// `PENDING` + `EVENT` pattern).
    pub(crate) fn send_async<T: Send + 'static>(
        &self,
        command: Command,
        discriminant1: impl Into<Mode::Discriminant>,
        make_discriminant2: impl FnOnce(&str) -> Mode::Discriminant + Send + Sync + 'static,
        parse: impl Fn(&str) -> std::io::Result<T> + Send + 'static,
    ) -> ChannelResult<std::io::Result<T>> {
        if command.len() > self.channel_info.max_line_size() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!(
                    "Command too long. Max line size: {}",
                    self.channel_info.max_line_size()
                ),
            ));
        }

        let (tx, rx) = oneshot::channel();

        self.dispatch(Task {
            command,
            discriminant: discriminant1.into(),
            callback: Box::new(move |result| {
                match result {
                    Ok((data, dispatcher)) => {
                        // NOTE: This will create for example `EventQuery("Bt2m2gYa")`.
                        let discriminant2 = make_discriminant2(data);

                        debug_assert!(
                            !(dispatcher.pending.iter())
                                .any(|task| task.discriminant == discriminant2)
                        );

                        // Register pending operation (receiving the final result).
                        dispatcher.register_pending(PendingTask {
                            discriminant: discriminant2,
                            callback: Box::new(move |res| {
                                let query_res = res.and_then(|(data, _)| parse(data));

                                let send_res = tx.send(query_res);

                                if let Err(error) = send_res {
                                    // Only log an error, as this would happen if the receiver is dropped.
                                    log_error!("Could not send response: {error}");
                                }
                            }),
                            is_user_initiated: false,
                        });
                    }

                    Err(error) => {
                        if let Err(send_error) = tx.send(Err(error)) {
                            // Only log an error, as this would happen if the receiver is dropped.
                            log_error!("Could not send response: {send_error}");
                        }
                    }
                }
            }),
        })
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::BrokenPipe, error.to_string()))?;
        self.poll_waker.wake()?;

        Ok(rx)
    }

    /// Sends a command as multiple commands if it’s too long.
    pub(crate) fn send_buffered<T: Default + Send + 'static>(
        &self,
        command: Command,
        discriminant: Mode::Discriminant,
        reduce: impl Fn(T, &str) -> std::io::Result<T> + Clone + Send + Sync + 'static,
    ) -> ChannelResult<std::io::Result<T>> {
        let buffer_size = self.channel_info.max_line_size();

        if command.len() <= buffer_size {
            return self.send(command, discriminant, move |data| {
                reduce(T::default(), data)
            });
        }

        let splits = command.split(buffer_size);

        self.send_splits(splits, discriminant, reduce)
    }

    /// Same as [`SonicChannel::send_buffered`], but allows mapping text chunks
    /// to different commands for first, intermediate and last splits.
    #[cfg(feature = "experimental-api")]
    pub(crate) fn send_buffered_complex<T: Default + Send + 'static>(
        &self,
        command: Command,
        intermediate_command: Command,
        discriminant: Mode::Discriminant,
        reduce: impl Fn(T, &str) -> std::io::Result<T> + Clone + Send + Sync + 'static,
    ) -> ChannelResult<std::io::Result<T>> {
        let buffer_size = self.channel_info.max_line_size();

        // PERF: Short-circuit if the whole fits on one line.
        if command.len() <= buffer_size {
            return self.send(command, discriminant, move |data| {
                reduce(T::default(), data)
            });
        }

        let intermediate_overhead =
            intermediate_command.prefix_len + intermediate_command.suffix_len;
        let intermediate_chunk_size = buffer_size - intermediate_overhead;

        let mut rest_content: &str = command.content();

        // NOTE: `+1` to account for backtracks (to split on spaces)
        //   and commands overhead variations.
        let mut splits: Vec<Command> =
            Vec::with_capacity((rest_content.len().div_ceil(intermediate_chunk_size)) + 1);

        while rest_content.len() > intermediate_chunk_size {
            let (head, tail) = split_on_whitespace(rest_content, intermediate_chunk_size);

            rest_content = tail;

            splits.push(intermediate_command.with_content(head));
        }

        let last_overhead = command.prefix_len + command.suffix_len;

        if intermediate_overhead < last_overhead {
            let (head, tail) = split_on_whitespace(rest_content, intermediate_chunk_size);

            rest_content = tail;

            splits.push(intermediate_command.with_content(head));
        }

        splits.push(command.with_content(rest_content));

        self.send_splits(splits, discriminant, reduce)
    }

    /// Sends multiple splits of a command and reduces all responses into a
    /// single result.
    fn send_splits<T: Default + Send + 'static>(
        &self,
        splits: Vec<Command>,
        discriminant: Mode::Discriminant,
        reduce: impl Fn(T, &str) -> std::io::Result<T> + Clone + Send + Sync + 'static,
    ) -> ChannelResult<std::io::Result<T>> {
        let mut final_rx: Option<oneshot::Receiver<std::io::Result<T>>> = None;

        for command in splits {
            let (tx, rx) = oneshot::channel::<std::io::Result<T>>();

            let previous_rx = final_rx.replace(rx);
            let reduce = reduce.clone();

            let task = Task {
                command,
                discriminant: discriminant.clone(),
                callback: Box::new(move |result| {
                    // NOTE: By referencing `previous_rx`, we keep the receiver
                    //   alive long enough so the channel is still open when a
                    //   result is sent, preventing misleading errors from
                    //   being logged.
                    let accumulator = match previous_rx {
                        Some(previous_rx) => {
                            let previous_res = previous_rx
                                // NOTE: We can have a very short timeout here
                                //   as a value is guaranteed to have already
                                //   arrived (by construction).
                                .recv_timeout(Duration::from_millis(10))
                                .unwrap_or_else(|error| {
                                    Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, error))
                                });
                            match previous_res {
                                Ok(t) => t,
                                err @ Err(_) => {
                                    if let Err(send_error) = tx.send(err) {
                                        // Only log an error, as this would happen if the receiver is dropped.
                                        log_error!("Could not send response: {send_error}");
                                    }
                                    return;
                                }
                            }
                        }
                        None => T::default(),
                    };

                    match result {
                        Ok((data, _tasks)) => {
                            let res = reduce(accumulator, data);
                            let send_res = tx.send(res);

                            if let Err(error) = send_res {
                                // Only log an error, as this would happen if the receiver is dropped.
                                log_error!("Could not send response: {error}");
                            }
                        }

                        Err(error) => {
                            if let Err(send_error) = tx.send(Err(error)) {
                                // Only log an error, as this would happen if the receiver is dropped.
                                log_error!("Could not send response: {send_error}");
                            }
                        }
                    }
                }),
            };

            self.dispatch(task).map_err(|error| {
                std::io::Error::new(std::io::ErrorKind::BrokenPipe, error.to_string())
            })?;
        }

        self.poll_waker.wake()?;

        // NOTE: Intermediate receivers will not be waited for, and potential
        //   errors will be discarded. However, not doing so would imply
        //   waiting for full roundtrips before sending the next chunk, which
        //   is very wasteful. Instead, we assume that a failing intermediate
        //   chunk would cause all chunks to fail (e.g. bad syntax). Also,
        //   because Sonic responses come in the same order as requests, we
        //   can be sure all messages have been processed by the time the last
        //   event is received.
        // SAFETY: We know for sure there is at least one chunk.
        Ok(final_rx.unwrap())
    }

    pub(crate) fn mark_closed(&mut self) {
        self.is_closed = true;
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.is_closed
    }
}

pub(crate) enum LastCommandLenRegister {
    Disabled,
    // TODO(perf): Make all channel commands take `&mut` and make this `usize`.
    //   It’s quite an impactful change so we’ll just use a `Disabled` option
    //   for now to avoid the downsides of atomicity on most client calls.
    Enabled(atomic::AtomicUsize),
}

impl LastCommandLenRegister {
    pub(crate) fn enabled() -> Self {
        Self::Enabled(atomic::AtomicUsize::new(0))
    }

    #[inline]
    fn register(&self, command: &Command) {
        match self {
            Self::Disabled => {}
            Self::Enabled(last_len) => last_len.store(command.len(), atomic::Ordering::Relaxed),
        }
    }

    pub(crate) fn get(&self) -> usize {
        match self {
            Self::Disabled => 0,
            Self::Enabled(last_len) => last_len.load(atomic::Ordering::Relaxed),
        }
    }
}

pub struct Command {
    value: Box<str>,
    prefix_len: usize,
    suffix_len: usize,
}

impl Command {
    pub fn new(value: Box<str>, prefix_len: usize, suffix_len: usize) -> Self {
        Self {
            value,
            prefix_len,
            suffix_len,
        }
    }

    /// Length, in bytes (not chars).
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.value.len()
    }

    /// Length, in bytes (not chars).
    pub fn content(&self) -> &str {
        &self.value[self.prefix_len..(self.value.len() - self.suffix_len)]
    }

    pub fn split(self, buffer_size: usize) -> Vec<Self> {
        let command_overhead = self.prefix_len + self.suffix_len;

        let mut content = self.content();

        let chunk_size = buffer_size - command_overhead;

        // NOTE: `+1` to account for backtracks (to split on spaces).
        let mut splits: Vec<Self> = Vec::with_capacity(content.len().div_ceil(chunk_size) + 1);

        log_debug!(
            "Splitting command (content length: {content_len}, chunk size: {chunk_size}).",
            content_len = content.len()
        );

        while !content.is_empty() {
            let (chunk, rest) = split_on_whitespace(content, chunk_size);
            splits.push(self.with_content(chunk));
            content = rest;
        }

        log_debug!("Split command into {} chunks.", splits.len());

        splits
    }

    fn with_content(&self, content: &str) -> Self {
        let mut value = String::with_capacity(self.prefix_len + content.len() + self.suffix_len);

        value.push_str(&self.value[..self.prefix_len]);
        value.push_str(content);
        value.push_str(&self.value[(self.value.len() - self.suffix_len)..]);

        Self {
            value: value.into_boxed_str(),
            prefix_len: self.prefix_len,
            suffix_len: self.suffix_len,
        }
    }
}

impl From<&str> for Command {
    fn from(value: &str) -> Self {
        Self {
            prefix_len: value.len(),
            suffix_len: 0,
            value: Box::from(value),
        }
    }
}

impl AsRef<[u8]> for Command {
    fn as_ref(&self) -> &[u8] {
        self.value.as_bytes()
    }
}

impl std::fmt::Debug for Command {
    /// This debug formatter prints:
    ///
    /// - `TRIGGER consolidate` -> `TRIGGER consolidate`
    /// - `SEARCH c b "term"` -> `SEARCH c b "term"`
    /// - `PUSH c b o "long sentence"` -> `PUSH c b o "long…[5 bytes]…ence"`
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.prefix_len + self.suffix_len < self.value.len() {
            // Print prefix.
            f.write_str(&self.value[..self.prefix_len])?;

            const CONTEXT_SIZE: usize = 10;

            let content = &self.content();
            if content.len() < 2 * CONTEXT_SIZE + 2 {
                // Print whole command (short content).
                f.write_str(content)?;
            } else {
                // Split long content and add ellipses.
                f.write_str(&content[..CONTEXT_SIZE])?;
                write!(f, "…[{} bytes]…", (content.len() - CONTEXT_SIZE * 2))?;
                f.write_str(&content[(content.len() - CONTEXT_SIZE)..])?;
            }

            // Print suffix.
            f.write_str(&self.value[(self.value.len() - self.suffix_len)..])
        } else {
            // Print whole command (nothing to split on).
            f.write_str(&self.value)
        }
    }
}

/// Splits a string on the last whitespace before `n` if it’s larger
/// than `n`. If the string contains no whitespace, splits on last UTF-8
/// character boundary.
fn split_on_whitespace(s: &str, n: usize) -> (&str, &str) {
    if s.len() <= n {
        return (s, &s[s.len()..]);
    }

    // Make sure we slice at a char boundary.
    let end = s.ceil_char_boundary(n);

    let start = (s.char_indices())
        .take_while(|(_, c)| c.is_ascii_whitespace())
        .last()
        .map_or(0, |(i, c)| i + c.len_utf8());

    // Search backward for the last whitespace.
    let chars = || s[start..end].char_indices().rev();
    if let Some(i) = (chars().skip(1))
        .zip(chars())
        .find_map(|((i1, c1), (i2, c2))| match (c1, c2) {
            // FIX: Do not split before an escaped newline at the very start of `s`,
            //   as it would yield an empty head (and cause callers to loop forever).
            ('\\', 'n' | 'r') if start + i1 > 0 => Some(i1),
            // FIX: Do not break escape sequences.
            ('\\', _) => None,
            _ if c2.is_ascii_whitespace() => Some(i2),
            _ => None,
        })
    {
        // Split before the whitespace.
        let (a, b) = s.split_at(start + i);

        // Skip whitespace in second slice.
        (a, b)
    } else {
        // Fallback to UTF-8 boundary if no whitespace exists.
        // SAFETY: We can safely unwrap here, as `s` cannot be empty.
        let i = s[..end].char_indices().last().unwrap().0;

        s.split_at(i)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_split_on_whitespace() {
        assert_eq!(split_on_whitespace("foo bar ", 10), ("foo bar ", ""));

        assert_eq!(
            split_on_whitespace("foobar foobar ", 10),
            ("foobar", " foobar ")
        );

        assert_eq!(split_on_whitespace("foo", 3), ("foo", ""));

        // NOTE: This isn’t ideal, but it would add branching to fix this case,
        //   which we honestly don’t care about.
        assert_eq!(split_on_whitespace("foobar", 3), ("fo", "obar"));

        assert_eq!(split_on_whitespace("cinéma", 4), ("cin", "éma"));

        // NOTE: This isn’t ideal, but it would add branching to fix this case,
        //   which we honestly don’t care about.
        assert_eq!(split_on_whitespace("cinéma", 5), ("cin", "éma"));

        // There used to be a bug caused by slicing at `1`:
        //
        // ```log
        // start byte index 1 is not a char boundary; it is inside '\u{a0}' (bytes 0..2) of ` km². `
        // ```
        //
        // This is a non-regression test.
        // NOTE: We usually don’t split on non-breaking spaces, and look for an
        //   ASCII space only, but if we don’t find an ASCII space we split on
        //   whatever UTF-8 boundary we find.
        assert_eq!(split_on_whitespace("300 km². ", 4), ("300", " km². "));

        // When some text is longer than `buffer_size` but contains no space except at
        // the start of it, there used to be a bug where `sonic_client` would end up
        // in an infinite loop. This test ensures the issue is gone for good.
        //
        // This is a non-regression test.
        assert_eq!(split_on_whitespace(" abcdefgh", 4), (" ab", "cdefgh"));

        // This is also a non-regression test, as the above test wasn’t
        // sufficient to catch a bug caused by newline escaping.
        assert_eq!(split_on_whitespace(r"\nabcdefgh", 5), (r"\nab", "cdefgh"));

        // Also make sure escapes stay with their escape sequence, even if it’s
        // a whitespace.
        assert_eq!(split_on_whitespace(r"\ abcdefgh", 5), (r"\ ab", "cdefgh"));

        // Split on escaped newlines (`escape_str` is ran before `split_on_whitespace`).
        let text = r"A list:\n\nAcaciapora\nAcalepha\nAcanthastrea\nAcanthocyathus";
        #[rustfmt::skip]
        assert_eq!(
            split_on_whitespace(text, 27),
            (r"A list:\n\nAcaciapora", r"\nAcalepha\nAcanthastrea\nAcanthocyathus")
        );
    }
}
