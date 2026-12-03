use std::{
    collections::VecDeque,
    io::SeekFrom,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    task::{Poll, Waker},
    time::Instant,
};

use anyhow::Context;
use dashmap::DashMap;

use librqbit_core::lengths::{CurrentPiece, Lengths, ValidPieceIndex};
use tokio::{
    io::{AsyncRead, AsyncSeek},
    sync::OwnedSemaphorePermit,
};
use tracing::{debug, trace};

use crate::{ManagedTorrent, file_info::FileInfo, storage::TorrentStorage};

use super::{ManagedTorrentHandle, TorrentMetadata};

type StreamId = usize;

// magnolia: 128 mb lookahead on desktop (96 mb on mobile/TV to fit comfortably inside the
// 256 mb disk budget). once the window is claimed, desktop peers fall back to natural order
// while disk-budgeted mobile/TV peers wait on new_pieces_notify as the window slides forward.
#[cfg(any(target_os = "android", target_os = "ios"))]
const PER_STREAM_BUF_DEFAULT: u64 = 96 * 1024 * 1024;
#[cfg(not(any(target_os = "android", target_os = "ios")))]
const PER_STREAM_BUF_DEFAULT: u64 = 128 * 1024 * 1024;

// magnolia: pieces pinned against eviction (container headers, SeekHead/Cues/moov index, and
// a behind-playhead safety margin so concurrent reads and short rewinds stay on disk).
const HEAD_PIN_BYTES: u64 = 6 * 1024 * 1024;
const TAIL_PIN_BYTES: u64 = 4 * 1024 * 1024;
const KEEP_BEHIND_BYTES: u64 = 24 * 1024 * 1024;

// magnolia: pieces at the front of each stream that playback is waiting on; several peers
// may download one of these together instead of leaving it to a single peer.
const CRITICAL_PIECES_PER_STREAM: usize = 2;

struct StreamState {
    file_id: usize,
    // magnolia: how far ahead of the position this stream prioritises pieces
    lookahead: u64,
    file_len: u64,
    file_abs_offset: u64,
    position: u64,
    waker: Option<Waker>,
}

fn piece_range_for_window<'a>(
    start: u64,
    end: u64,
    lengths: &'a Lengths,
) -> impl Iterator<Item = ValidPieceIndex> + use<'a> {
    let dpl = lengths.default_piece_length();
    let start_id: u32 = (start / dpl as u64).try_into().unwrap_or(0);
    let end_id: u32 = if end > start {
        end.div_ceil(dpl as u64).try_into().unwrap_or(start_id)
    } else {
        start_id
    };
    (start_id..end_id).filter_map(|i| lengths.validate_piece_index(i))
}

impl StreamState {
    fn current_piece(&self, lengths: &Lengths) -> Option<CurrentPiece> {
        lengths.compute_current_piece(self.position, self.file_abs_offset)
    }

    fn queue<'a>(&self, lengths: &'a Lengths) -> impl Iterator<Item = ValidPieceIndex> + use<'a> {
        let start = self.file_abs_offset + self.position;
        let end = (start + self.lookahead).min(self.file_abs_offset + self.file_len);
        piece_range_for_window(start, end, lengths)
    }
}

#[derive(Default)]
pub(crate) struct TorrentStreams {
    next_stream_id: AtomicUsize,
    streams: DashMap<StreamId, StreamState>,
    // magnolia: last playback position per file_id -> (position, file_abs_offset, file_len)
    // so brief gaps between HTTP range requests still preserve the active streaming window.
    last_positions: DashMap<usize, (u64, u64, u64)>,
}

impl TorrentStreams {
    fn next_id(&self) -> usize {
        self.next_stream_id.fetch_add(1, Ordering::Relaxed)
    }

    fn register_waker(&self, stream_id: StreamId, waker: Waker) {
        if let Some(mut s) = self.streams.get_mut(&stream_id) {
            let vm = s.value_mut();
            vm.waker = Some(waker);
        }
    }

    // Interleave 1st, 2nd etc pieces from each active stream in turn.
    pub(crate) fn iter_next_pieces<'a>(
        &'a self,
        lengths: &'a Lengths,
    ) -> impl Iterator<Item = ValidPieceIndex> + 'a {
        struct Interleave<I> {
            all: VecDeque<I>,
        }

        impl<I: Iterator<Item = ValidPieceIndex>> Iterator for Interleave<I> {
            type Item = ValidPieceIndex;

            fn next(&mut self) -> Option<Self::Item> {
                while let Some(mut it) = self.all.pop_front() {
                    if let Some(piece) = it.next() {
                        self.all.push_back(it);
                        return Some(piece);
                    }
                }
                None
            }
        }

        let mut all: Vec<_> = if !self.streams.is_empty() {
            self.streams
                .iter()
                .map(|s| {
                    let start = s.file_abs_offset + s.position;
                    let end = (start + s.lookahead).min(s.file_abs_offset + s.file_len);
                    piece_range_for_window(start, end, lengths)
                })
                .collect()
        } else {
            self.last_positions
                .iter()
                .map(|entry| {
                    let &(pos, f_off, f_len) = entry.value();
                    let start = f_off + pos;
                    let end = (start + PER_STREAM_BUF_DEFAULT).min(f_off + f_len);
                    piece_range_for_window(start, end, lengths)
                })
                .collect()
        };

        // Shuffle to decrease determinism and make queueing fairer.
        use rand::seq::SliceRandom;
        all.shuffle(&mut rand::rng());

        Interleave { all: all.into() }
    }

    pub(crate) fn is_streaming(&self) -> bool {
        !self.streams.is_empty()
    }

    pub(crate) fn has_stream_context(&self) -> bool {
        !self.streams.is_empty() || !self.last_positions.is_empty()
    }

    /// magnolia: returns true if `piece_id` overlaps pinned head/tail metadata ranges or any
    /// active/recent playback window `[pos - KEEP_BEHIND_BYTES, pos + lookahead)`.
    pub(crate) fn is_piece_protected(
        &self,
        piece_id: ValidPieceIndex,
        lengths: &Lengths,
        file_infos: &crate::FileInfos,
    ) -> bool {
        let dpl = lengths.default_piece_length() as u64;
        let p_start = piece_id.get() as u64 * dpl;
        let p_end = p_start + lengths.piece_length(piece_id) as u64;
        let overlaps = |w_start: u64, w_end: u64| -> bool { p_start < w_end && p_end > w_start };

        for s in self.streams.iter() {
            let f_start = s.file_abs_offset;
            let f_end = f_start + s.file_len;
            if overlaps(f_start, f_start + HEAD_PIN_BYTES.min(s.file_len)) {
                return true;
            }
            if overlaps(f_end.saturating_sub(TAIL_PIN_BYTES), f_end) {
                return true;
            }
            let win_start = f_start + s.position.saturating_sub(KEEP_BEHIND_BYTES);
            let win_end = (f_start + s.position + s.lookahead).min(f_end);
            if overlaps(win_start, win_end) {
                return true;
            }
        }

        for entry in self.last_positions.iter() {
            let file_id = *entry.key();
            let &(pos, f_start, f_len) = entry.value();
            let f_end = f_start + f_len;
            if overlaps(f_start, f_start + HEAD_PIN_BYTES.min(f_len)) {
                return true;
            }
            if overlaps(f_end.saturating_sub(TAIL_PIN_BYTES), f_end) {
                return true;
            }
            let has_live_stream = self.streams.iter().any(|s| s.file_id == file_id);
            if !has_live_stream {
                let win_start = f_start + pos.saturating_sub(KEEP_BEHIND_BYTES);
                let win_end = (f_start + pos + PER_STREAM_BUF_DEFAULT).min(f_end);
                if overlaps(win_start, win_end) {
                    return true;
                }
            }
        }

        if self.streams.is_empty() && self.last_positions.is_empty() {
            for fi in file_infos.iter() {
                if fi.attrs.padding || fi.len == 0 {
                    continue;
                }
                let f_start = fi.offset_in_torrent;
                let f_end = f_start + fi.len;
                if overlaps(f_start, f_start + HEAD_PIN_BYTES.min(fi.len))
                    || overlaps(f_end.saturating_sub(TAIL_PIN_BYTES), f_end)
                {
                    return true;
                }
            }
        }

        false
    }

    pub(crate) fn critical_pieces(&self, lengths: &Lengths) -> Vec<ValidPieceIndex> {
        let mut pieces = Vec::new();
        for stream in self.streams.iter() {
            for piece in stream.queue(lengths).take(CRITICAL_PIECES_PER_STREAM) {
                if !pieces.contains(&piece) {
                    pieces.push(piece);
                }
            }
        }
        pieces
    }

    pub(crate) fn wake_streams_on_piece_completed(
        &self,
        piece_id: ValidPieceIndex,
        lengths: &Lengths,
    ) {
        for mut w in self.streams.iter_mut() {
            if w.value().current_piece(lengths).map(|p| p.id) == Some(piece_id)
                && let Some(waker) = w.value_mut().waker.take()
            {
                debug!(
                    stream_id = *w.key(),
                    piece_id = piece_id.get(),
                    "waking stream"
                );
                waker.wake();
            }
        }
    }

    fn drop_stream(&self, stream_id: StreamId) -> Option<StreamState> {
        debug!(stream_id, "dropping stream");
        let removed = self.streams.remove(&stream_id).map(|s| s.1);
        if let Some(ref s) = removed
            && s.lookahead > HEAD_PIN_BYTES
        {
            self.last_positions
                .insert(s.file_id, (s.position, s.file_abs_offset, s.file_len));
        }
        removed
    }

    pub(crate) fn streamed_file_ids(&self) -> impl Iterator<Item = usize> + '_ {
        self.streams.iter().map(|s| s.value().file_id)
    }
}

pub struct FileStream {
    torrent: ManagedTorrentHandle,
    metadata: Arc<TorrentMetadata>,
    streams: Arc<TorrentStreams>,
    stream_id: usize,
    file_id: usize,
    position: u64,

    // file params
    file_len: u64,
    file_torrent_abs_offset: u64,

    _blocking_permit: OwnedSemaphorePermit,
}

macro_rules! map_io_err {
    ($e:expr) => {
        $e.map_err(|e| std::io::Error::new(std::io::ErrorKind::Other, e))
    };
}

macro_rules! poll_try_io {
    ($e:expr) => {{
        let e = map_io_err!($e);
        match e {
            Ok(r) => r,
            Err(e) => {
                debug!("stream error {e:#}");
                return Poll::Ready(Err(e));
            }
        }
    }};
}

impl AsyncRead for FileStream {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        tbuf: &mut tokio::io::ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        // if the file is over, return 0
        if self.position == self.file_len {
            debug!(
                stream_id = self.stream_id,
                file_id = self.file_id,
                "stream completed, EOF"
            );
            return Poll::Ready(Ok(()));
        }

        let current = poll_try_io!(
            self.metadata
                .lengths()
                .compute_current_piece(self.position, self.file_torrent_abs_offset)
                .context("invalid position")
        );

        // if the piece is not there, register to wake when it is
        // check if we have the piece for real
        let have = poll_try_io!(self.torrent.with_chunk_tracker(|ct| {
            let have = ct.get_have_pieces().as_slice()[current.id.get() as usize];
            if !have {
                self.streams
                    .register_waker(self.stream_id, cx.waker().clone());
            }
            have
        }));
        if !have {
            debug!(stream_id = self.stream_id, file_id = self.file_id, piece_id = %current.id, "poll pending, not have");
            return Poll::Pending;
        }

        // actually stream the piece
        let buf = tbuf.initialize_unfilled();
        let file_remaining = self.file_len - self.position;
        let bytes_to_read: usize = poll_try_io!(
            (buf.len() as u64)
                .min(current.piece_remaining as u64)
                .min(file_remaining)
                .try_into()
        );

        let buf = &mut buf[..bytes_to_read];

        let start = Instant::now();
        let did_read = poll_try_io!(self.torrent.shared.spawner.block_in_place(|| {
            self.torrent.with_state(|s| match s {
                crate::ManagedTorrentState::Paused(p) => {
                    if !p.chunk_tracker.get_have_pieces().as_slice()[current.id.get() as usize] {
                        self.streams
                            .register_waker(self.stream_id, cx.waker().clone());
                        return Ok(false);
                    }
                    p.files.pread_exact(self.file_id, self.position, buf)?;
                    Ok(true)
                }
                crate::ManagedTorrentState::Live(l) => {
                    let _ppl = {
                        let g = l.lock_read("poll_read_recheck");
                        if !g.get_chunks()?.is_piece_have(current.id) {
                            self.streams
                                .register_waker(self.stream_id, cx.waker().clone());
                            l.new_pieces_notify.notify_waiters();
                            return Ok(false);
                        }
                        l.lock_read_piece(current.id)
                    };
                    l.files.pread_exact(self.file_id, self.position, buf)?;
                    Ok(true)
                }
                s => anyhow::bail!("poll_read: invalid state: {}", s.name()),
            })
        }));
        if !did_read {
            return Poll::Pending;
        }

        trace!(
            buflen = buf.len(),
            stream_id = self.stream_id,
            file_id = self.file_id,
            read_time = ?start.elapsed(),
            "will write bytes"
        );

        self.as_mut().advance(bytes_to_read as u64);
        tbuf.advance(bytes_to_read);

        Poll::Ready(Ok(()))
    }
}

impl AsyncSeek for FileStream {
    fn start_seek(
        mut self: std::pin::Pin<&mut Self>,
        position: std::io::SeekFrom,
    ) -> std::io::Result<()> {
        let end_i64 = map_io_err!(TryInto::<i64>::try_into(self.file_len))?;
        let new_pos: i64 = match position {
            SeekFrom::Start(s) => map_io_err!(s.try_into())?,
            SeekFrom::End(e) => map_io_err!(TryInto::<i64>::try_into(self.file_len))? + e,
            SeekFrom::Current(o) => map_io_err!(TryInto::<i64>::try_into(self.position))? + o,
        };

        if new_pos < 0 || new_pos > end_i64 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                anyhow::anyhow!("invalid seek"),
            ));
        }

        self.as_mut().set_position(map_io_err!(new_pos.try_into())?);
        debug!(stream_id = self.stream_id, position = self.position, "seek");
        Ok(())
    }

    fn poll_complete(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
    ) -> Poll<std::io::Result<u64>> {
        Poll::Ready(Ok(self.position))
    }
}

impl Drop for FileStream {
    fn drop(&mut self) {
        self.streams.drop_stream(self.stream_id);
    }
}

impl ManagedTorrent {
    fn with_storage_and_file<F, R>(
        &self,
        file_id: usize,
        f: F,
        metadata: &TorrentMetadata,
    ) -> anyhow::Result<R>
    where
        F: FnOnce(&dyn TorrentStorage, &FileInfo) -> R,
    {
        self.with_state(|s| {
            let files = match s {
                crate::ManagedTorrentState::Paused(p) => &*p.files,
                crate::ManagedTorrentState::Live(l) => &*l.files,
                s => anyhow::bail!("with_storage_and_file: invalid state: {}", s.name()),
            };
            let fi = metadata.file_infos.get(file_id).context("invalid file")?;
            Ok(f(files, fi))
        })
    }

    fn streams(&self) -> anyhow::Result<Arc<TorrentStreams>> {
        self.with_state(|s| match s {
            crate::ManagedTorrentState::Paused(p) => Ok(p.streams.clone()),
            crate::ManagedTorrentState::Live(l) => Ok(l.streams.clone()),
            s => anyhow::bail!("streams: invalid state {}", s.name()),
        })
    }

    fn notify_stream_moved(&self) {
        self.with_state(|state| {
            if let crate::ManagedTorrentState::Live(l) = state {
                l.new_pieces_notify.notify_waiters();
            }
        });
    }

    fn maybe_reconnect_needed_peers_for_file(&self, file_id: usize) -> bool {
        // If we have the full file, don't bother.
        if self.is_file_finished(file_id) {
            return false;
        }
        self.with_state(|state| {
            if let crate::ManagedTorrentState::Live(l) = &state {
                l.reconnect_all_not_needed_peers();
            }
        });
        true
    }

    fn is_file_finished(&self, file_id: usize) -> bool {
        let metadata = self.metadata.load();
        let metadata = match metadata.as_ref() {
            Some(r) => r,
            None => return false,
        };
        // TODO: would be nice to remove locking
        self.with_chunk_tracker(|ct| ct.is_file_finished(&metadata.file_infos[file_id]))
            .unwrap_or(false)
    }

    pub async fn stream(self: Arc<Self>, file_id: usize) -> anyhow::Result<FileStream> {
        let metadata = self
            .metadata
            .load_full()
            .context("torrent metadata is not resolved")?;
        let (fd_len, fd_offset) = self.with_storage_and_file(
            file_id,
            |_fd, fi| (fi.len, fi.offset_in_torrent),
            &metadata,
        )?;
        let streams = self.streams()?;
        let blocking_permit = self.shared().spawner.semaphore().acquire_owned().await?;
        let s = FileStream {
            stream_id: streams.next_id(),
            streams: streams.clone(),
            file_id,
            position: 0,

            file_len: fd_len,
            file_torrent_abs_offset: fd_offset,
            _blocking_permit: blocking_permit,
            torrent: self,
            metadata,
        };
        s.torrent.maybe_reconnect_needed_peers_for_file(file_id);
        streams.streams.insert(
            s.stream_id,
            StreamState {
                file_id,
                position: 0,
                waker: None,
                file_len: fd_len,
                file_abs_offset: fd_offset,
                lookahead: PER_STREAM_BUF_DEFAULT,
            },
        );
        s.torrent.notify_stream_moved();

        debug!(stream_id = s.stream_id, file_id, "started stream");

        Ok(s)
    }
}

impl FileStream {
    pub fn position(&self) -> u64 {
        self.position
    }

    fn advance(&mut self, diff: u64) {
        self.set_position(self.position + diff)
    }

    fn set_position(&mut self, new_pos: u64) {
        let old_pos = self.position;
        self.position = new_pos;
        let mut lookahead = PER_STREAM_BUF_DEFAULT;
        if let Some(mut s) = self.streams.streams.get_mut(&self.stream_id) {
            s.value_mut().position = new_pos;
            lookahead = s.value().lookahead;
        }
        if lookahead > HEAD_PIN_BYTES {
            self.streams.last_positions.insert(
                self.file_id,
                (new_pos, self.file_torrent_abs_offset, self.file_len),
            );
        }
        let dpl = self.metadata.lengths().default_piece_length() as u64;
        if dpl > 0
            && (self.file_torrent_abs_offset + old_pos) / dpl
                != (self.file_torrent_abs_offset + new_pos) / dpl
        {
            self.torrent.notify_stream_moved();
        }
    }

    pub fn len(&self) -> u64 {
        self.file_len
    }

    /// magnolia: limit how far ahead this stream prioritises pieces. a read that only needs a
    /// small range, like the container header, shouldn't pull a whole playback window.
    pub fn set_lookahead(&mut self, bytes: u64) {
        if let Some(mut s) = self.streams.streams.get_mut(&self.stream_id) {
            s.value_mut().lookahead = bytes.max(1);
        }
    }
}
