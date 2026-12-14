use std::collections::{HashMap, HashSet};
#[cfg(not(windows))]
use std::fs::Metadata;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

/// Hard cap per JSONL line (16 MiB) so malformed or giant lines cannot exhaust memory.
pub const MAX_LINE_BYTES: usize = 16 * 1024 * 1024;

const SAMPLE_BYTES: usize = 128;

#[derive(Debug, Clone, Copy)]
struct Checkpoint {
    head: [u8; SAMPLE_BYTES],
    tail: [u8; SAMPLE_BYTES],
}

impl Checkpoint {
    const EMPTY: Self = Self {
        head: [0; SAMPLE_BYTES],
        tail: [0; SAMPLE_BYTES],
    };

    fn extend(&mut self, offset: u64, bytes: &[u8]) {
        if offset < SAMPLE_BYTES as u64 {
            let start = offset as usize;
            let n = bytes.len().min(SAMPLE_BYTES - start);
            self.head[start..start + n].copy_from_slice(&bytes[..n]);
        }
        let n = bytes.len().min(SAMPLE_BYTES);
        self.tail.copy_within(n.., 0);
        self.tail[SAMPLE_BYTES - n..].copy_from_slice(&bytes[bytes.len() - n..]);
    }

    // The newly opened file starts at zero; a successful check leaves it at offset.
    fn matches(&self, file: &mut File, offset: u64, metrics: &TailerMetrics) -> io::Result<bool> {
        let head_len = offset.min(SAMPLE_BYTES as u64) as usize;
        let tail_len = (offset - head_len as u64).min(SAMPLE_BYTES as u64) as usize;
        let mut sample = [0; SAMPLE_BYTES];
        let mut compare = |file: &mut File, expected: &[u8]| {
            let sample = &mut sample[..expected.len()];
            match file.read_exact(sample) {
                Ok(()) => (),
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
                Err(e) => return Err(e),
            }
            metrics
                .bytes_read
                .fetch_add(sample.len() as u64, Ordering::Relaxed);
            Ok(sample == expected)
        };
        if !compare(file, &self.head[..head_len])? {
            return Ok(false);
        }
        let tail_start = offset - tail_len as u64;
        if tail_start > head_len as u64 {
            file.seek(SeekFrom::Start(tail_start))?;
        }
        compare(file, &self.tail[SAMPLE_BYTES - tail_len..])
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[cfg_attr(not(windows), derive(Copy))]
pub struct FileKey {
    #[cfg(unix)]
    pub dev: u64,
    #[cfg(unix)]
    pub ino: u64,
    #[cfg(windows)]
    pub handle: std::sync::Arc<same_file::Handle>,
    #[cfg(not(any(unix, windows)))]
    pub path_hash: u64,
    #[cfg(not(any(unix, windows)))]
    pub created_nanos: u128,
}

impl FileKey {
    #[cfg(not(windows))]
    pub fn from_metadata(path: &Path, meta: &Metadata) -> Self {
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let _ = path;
            Self {
                dev: meta.dev(),
                ino: meta.ino(),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            use std::hash::{Hash, Hasher};
            let mut hasher = std::collections::hash_map::DefaultHasher::new();
            path.hash(&mut hasher);
            let created_nanos = meta
                .created()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            Self {
                path_hash: hasher.finish(),
                created_nanos,
            }
        }
    }

    #[cfg(windows)]
    pub fn from_file(file: &File) -> io::Result<Self> {
        Ok(Self {
            handle: std::sync::Arc::new(same_file::Handle::from_file(file.try_clone()?)?),
        })
    }
}

#[derive(Debug, Clone)]
pub struct TailCursor<S> {
    pub key: FileKey,
    pub offset: u64,
    pub mtime_nanos: u128,
    pub state: S,
    pub oversized_lines_skipped: u64,
}

#[derive(Debug)]
struct CachedTail<S> {
    cursor: TailCursor<S>,
    checkpoint: Checkpoint,
    partial_metadata: Option<(u64, u128)>,
}

impl<S> CachedTail<S> {
    fn unchanged(&self, key: &FileKey, len: u64, mtime: u128) -> bool {
        self.partial_metadata.is_none()
            && self.cursor.key == *key
            && self.cursor.offset == len
            && self.cursor.mtime_nanos == mtime
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TailOutcome {
    /// File unchanged (zero reads; Windows opens once to verify file identity).
    Unchanged,
    /// Parsed one or more complete lines (or reset after rotation/truncation).
    Updated { lines_read: usize, bytes_read: u64 },
    /// Transient sharing violation / permission denied (retryable on next tick).
    Retryable,
}

#[derive(Debug, Default)]
pub struct TailerMetrics {
    pub opens: AtomicU64,
    pub bytes_read: AtomicU64,
    pub stat_short_circuits: AtomicU64,
}

impl TailerMetrics {
    pub fn opens(&self) -> u64 {
        self.opens.load(Ordering::Relaxed)
    }

    pub fn bytes_read(&self) -> u64 {
        self.bytes_read.load(Ordering::Relaxed)
    }

    pub fn reset(&self) {
        self.opens.store(0, Ordering::Relaxed);
        self.bytes_read.store(0, Ordering::Relaxed);
        self.stat_short_circuits.store(0, Ordering::Relaxed);
    }
}

/// Generic incremental JSONL tailer cache keyed by canonicalized/normalized file path.
#[derive(Debug)]
pub struct TailerCache<S> {
    cursors: HashMap<PathBuf, CachedTail<S>>,
    pub metrics: TailerMetrics,
}

impl<S> Default for TailerCache<S> {
    fn default() -> Self {
        Self {
            cursors: HashMap::new(),
            metrics: TailerMetrics::default(),
        }
    }
}

impl<S: Default> TailerCache<S> {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn len(&self) -> usize {
        self.cursors.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cursors.is_empty()
    }

    pub fn get(&self, path: &Path) -> Option<&TailCursor<S>> {
        self.cursors.get(path).map(|tail| &tail.cursor)
    }

    pub fn get_mut(&mut self, path: &Path) -> Option<&mut TailCursor<S>> {
        self.cursors.get_mut(path).map(|tail| &mut tail.cursor)
    }

    /// Evict cursors for dead/closed files.
    pub fn retain_paths(&mut self, active: &HashSet<PathBuf>) {
        self.cursors.retain(|k, _| active.contains(k));
    }

    /// Incrementally tail `path`, invoking `fold_line(&mut state, line)` for each new
    /// complete `\n`-terminated line.
    ///
    /// Safety guarantees:
    /// - Single `symlink_metadata` check rejects symlinks, directories, and special files.
    /// - On Unix, verifies opened `File::metadata()` matches `(dev, ino)` to prevent TOCTOU swaps.
    /// - On Windows, checks volume/file IDs on every tick; keeps an identity handle to prevent ID reuse.
    /// - Caps line buffers at `MAX_LINE_BYTES` (16 MiB), safely draining oversized lines.
    /// - Never advances `offset` across an incomplete trailing line without `\n`.
    /// - Decodes bytes with `String::from_utf8_lossy` so invalid UTF-8 never halts tailing.
    /// - Only updates `mtime_nanos` once `offset == file_len`.
    ///
    /// Shrinks and equal-length modifications are replayed. Before continuing an apparent
    /// append, compare the first and last 128 bytes of the *committed* prefix. Rewrites
    /// preserving both samples can look like appends; same-key, same-length rewrites
    /// with unchanged mtime are indistinguishable on the metadata-only fast path.
    pub fn tail_file<F>(&mut self, path: &Path, mut fold_line: F) -> io::Result<TailOutcome>
    where
        F: FnMut(&mut S, &str),
    {
        let meta = match fs::symlink_metadata(path) {
            Ok(m) => m,
            Err(e) if is_retryable_io(&e) => return Ok(TailOutcome::Retryable),
            Err(e) => return Err(e),
        };

        if !meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "Refusing to tail non-regular file or symlink: {}",
                    path.display()
                ),
            ));
        }

        #[cfg(not(windows))]
        let file_key = FileKey::from_metadata(path, &meta);
        let mtime_nanos = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);

        #[cfg(not(windows))]
        if let Some(existing) = self.cursors.get(path)
            && existing.unchanged(&file_key, meta.len(), mtime_nanos)
        {
            self.metrics
                .stat_short_circuits
                .fetch_add(1, Ordering::Relaxed);
            return Ok(TailOutcome::Unchanged);
        }

        let mut file = match File::open(path) {
            Ok(f) => f,
            Err(e) if is_retryable_io(&e) => return Ok(TailOutcome::Retryable),
            Err(e) => return Err(e),
        };
        self.metrics.opens.fetch_add(1, Ordering::Relaxed);

        let opened_meta = file.metadata()?;
        if !opened_meta.file_type().is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Opened path is no longer a regular file",
            ));
        }

        #[cfg(not(windows))]
        let opened_key = FileKey::from_metadata(path, &opened_meta);
        #[cfg(windows)]
        let opened_key = match FileKey::from_file(&file) {
            Ok(key) => key,
            Err(e) if is_retryable_io(&e) => return Ok(TailOutcome::Retryable),
            Err(e) => return Err(e),
        };
        #[cfg(unix)]
        if opened_key != file_key {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "File identity changed between stat and open (possible symlink race)",
            ));
        }

        let opened_len = opened_meta.len();
        let opened_mtime = opened_meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(mtime_nanos);

        #[cfg(windows)]
        if let Some(existing) = self.cursors.get(path)
            && existing.unchanged(&opened_key, opened_len, opened_mtime)
        {
            self.metrics
                .stat_short_circuits
                .fetch_add(1, Ordering::Relaxed);
            return Ok(TailOutcome::Unchanged);
        }

        let CachedTail {
            cursor,
            checkpoint,
            partial_metadata,
        } = self
            .cursors
            .entry(path.to_path_buf())
            .or_insert_with(|| CachedTail {
                cursor: TailCursor {
                    #[cfg(not(windows))]
                    key: opened_key,
                    #[cfg(windows)]
                    key: opened_key.clone(),
                    offset: 0,
                    mtime_nanos: 0,
                    state: S::default(),
                    oversized_lines_skipped: 0,
                },
                checkpoint: Checkpoint::EMPTY,
                partial_metadata: None,
            });

        let (previous_len, previous_mtime) =
            partial_metadata.unwrap_or((cursor.offset, cursor.mtime_nanos));
        let rotated_or_truncated = cursor.key != opened_key
            || opened_len < cursor.offset
            || opened_len < previous_len
            || (cursor.offset > 0
                && ((opened_len == previous_len && opened_mtime != previous_mtime)
                    || !checkpoint.matches(&mut file, cursor.offset, &self.metrics)?));
        if rotated_or_truncated {
            file.rewind()?;
            cursor.key = opened_key;
            cursor.offset = 0;
            cursor.mtime_nanos = 0;
            cursor.state = S::default();
            cursor.oversized_lines_skipped = 0;
            *checkpoint = Checkpoint::EMPTY;
            *partial_metadata = None;
        }

        let mut reader = BufReader::with_capacity(64 * 1024, file);

        let mut lines_read = 0usize;
        let mut total_bytes = 0u64;
        let mut line_buf: Vec<u8> = Vec::with_capacity(4096);

        loop {
            line_buf.clear();
            let read_res = read_bounded_line(
                &mut reader,
                &mut line_buf,
                MAX_LINE_BYTES,
                cursor.offset,
                checkpoint,
            )?;
            match read_res {
                BoundedLine::Eof => break,
                BoundedLine::Incomplete => {
                    // Partial line at EOF without '\n': do NOT advance cursor.offset.
                    break;
                }
                BoundedLine::Complete(n) => {
                    cursor.offset = cursor.offset.saturating_add(n as u64);
                    total_bytes = total_bytes.saturating_add(n as u64);
                    self.metrics
                        .bytes_read
                        .fetch_add(n as u64, Ordering::Relaxed);

                    // Strip trailing \n and optional \r
                    if line_buf.ends_with(b"\n") {
                        line_buf.pop();
                    }
                    if line_buf.ends_with(b"\r") {
                        line_buf.pop();
                    }
                    if !line_buf.is_empty() {
                        let text = String::from_utf8_lossy(&line_buf);
                        fold_line(&mut cursor.state, &text);
                        lines_read += 1;
                    }
                }
                BoundedLine::OversizedComplete(n) => {
                    cursor.offset = cursor.offset.saturating_add(n as u64);
                    total_bytes = total_bytes.saturating_add(n as u64);
                    self.metrics
                        .bytes_read
                        .fetch_add(n as u64, Ordering::Relaxed);
                    cursor.oversized_lines_skipped =
                        cursor.oversized_lines_skipped.saturating_add(1);
                }
                BoundedLine::OversizedIncomplete => {
                    // Giant incomplete line at EOF: wait for newline without advancing offset.
                    break;
                }
            }
        }

        // Only update mtime_nanos when cursor reached the full file length so an incomplete
        // trailing line won't be permanently skipped if the writer finishes within the same mtime tick.
        if cursor.offset == opened_len {
            cursor.mtime_nanos = opened_mtime;
            *partial_metadata = None;
        } else {
            *partial_metadata = Some((opened_len, opened_mtime));
        }

        if lines_read > 0 || rotated_or_truncated {
            Ok(TailOutcome::Updated {
                lines_read,
                bytes_read: total_bytes,
            })
        } else {
            Ok(TailOutcome::Unchanged)
        }
    }
}

enum BoundedLine {
    Eof,
    Incomplete,
    Complete(usize),
    OversizedComplete(usize),
    OversizedIncomplete,
}

fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    out: &mut Vec<u8>,
    max_bytes: usize,
    offset: u64,
    checkpoint: &mut Checkpoint,
) -> io::Result<BoundedLine> {
    let mut total = 0usize;
    let mut oversized = false;
    let mut pending = None;

    loop {
        let available = match reader.fill_buf() {
            Ok(buf) => buf,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };

        if available.is_empty() {
            if total == 0 {
                return Ok(BoundedLine::Eof);
            }
            return Ok(if oversized {
                BoundedLine::OversizedIncomplete
            } else {
                BoundedLine::Incomplete
            });
        }

        let newline = available.iter().position(|&b| b == b'\n');
        let take = newline.map_or(available.len(), |pos| pos + 1);
        let bytes = &available[..take];
        let pos = offset + total as u64;
        if newline.is_some() {
            if let Some(partial) = pending {
                *checkpoint = partial;
            }
            checkpoint.extend(pos, bytes);
        } else {
            // A spanning line may still be incomplete at EOF. Publish its evidence
            // only once the newline arrives, at the same boundary as cursor.offset.
            pending.get_or_insert(*checkpoint).extend(pos, bytes);
        }
        total += take;
        if !oversized && total <= max_bytes {
            out.extend_from_slice(bytes);
        } else {
            oversized = true;
            out.clear();
        }
        reader.consume(take);
        if newline.is_some() {
            return Ok(if oversized {
                BoundedLine::OversizedComplete(total)
            } else {
                BoundedLine::Complete(total)
            });
        }
    }
}

fn is_retryable_io(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::PermissionDenied {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_SHARING_VIOLATION (32) or ERROR_LOCK_VIOLATION (33)
        if matches!(err.raw_os_error(), Some(32 | 33)) {
            return true;
        }
    }
    false
}
