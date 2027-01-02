//! Local history: timestamped copies of a file's contents, kept outside the
//! file itself so an earlier version stays reachable after its buffer is
//! closed or vimcode restarts (VS Code's "Local History").
//!
//! Copies are taken after each successful save and just before a buffer's
//! text is replaced from disk (autoread, `:e!`, project replace, Source
//! Control discard/revert), and browsed with `:LocalHistory`.
//!
//! # Layout
//!
//! Everything lives under [`default_dir`] (`vimcode_config_dir()/local_history/`):
//!
//! ```text
//! local_history/
//!   <fnv1a-64 of canonical path>/        one directory per file
//!     <unix-ms>-<pid>-<seq>.hist         one file per entry
//! ```
//!
//! Each entry carries a small header (original path, reason, timestamp,
//! body length) followed by the raw text. The path is stored as a lossless
//! hex encoding of its raw bytes, so a non-UTF-8 path or one containing a
//! newline still round-trips; it's what entries are matched on, so two
//! paths whose hashes collide never see each other's history. Listing
//! reads only this header, bounded, never the body. Entry file names embed
//! the writing process's PID and a per-process sequence number, so two
//! vimcode processes recording history for the same file at the same
//! millisecond never overwrite each other. Every entry is written to a
//! temporary file and renamed into place, so a reader never sees a
//! half-written entry. On Unix the directories are created `0700` and the
//! entries `0600`: a copy may contain secrets.
//!
//! Recording is best-effort: every error is returned to the caller, which
//! ignores it — a failure to write history never fails a save or reload.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// First line of an entry written by the original format: `path: ` is
/// `canonical.display()`, lossy for non-UTF-8 paths and ambiguous for a
/// path containing a newline. Still read so entries already on disk stay
/// listed and restorable.
const MAGIC_V1: &str = "VIMCODE_LOCAL_HISTORY_V1";

/// First line of every entry this module writes: `path-hex: ` is the
/// lossless hex encoding of the path's raw bytes ([`encode_path_hex`]), and
/// `len: ` is the body's byte length, read to skip a body read on dedupe
/// when the new content's length differs.
const MAGIC_V2: &str = "VIMCODE_LOCAL_HISTORY_V2";

/// File extension of a finished entry.
const ENTRY_EXT: &str = "hist";

/// Bytes of an entry read while looking for its header, as a safety bound
/// on a corrupt or truncated entry: [`read_header_text`] stops and returns
/// `None` once it has read this many bytes without finding the `---`
/// delimiter, rather than reading the rest of a (possibly huge,
/// `localhistorymaxfilesize`-sized) body line by line. A real header is a
/// few hundred bytes, so the normal read is nowhere near this bound.
///
/// On Windows with long-path support enabled, a path can be up to 32767
/// UTF-16 units, which the hex encoding below turns into roughly 128 KiB —
/// over this limit, so such an entry's header would never be found. Unix
/// `PATH_MAX` (4096 bytes, 8 KiB of hex) fits comfortably.
const HEADER_READ_LIMIT: u64 = 16 * 1024;

/// Entries older than this are removed by [`cleanup_older_than`].
pub const MAX_AGE: Duration = Duration::from_secs(30 * 24 * 60 * 60);

/// Counts calls to [`read_content`], the only function that reads an
/// entry's body, on the current thread. Tests use this to prove
/// `record()` stays off the body on the common path; thread-local so it
/// isn't perturbed by other tests' bodies read concurrently on other
/// threads.
#[cfg(test)]
thread_local! {
    static BODY_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The current thread's [`BODY_READS`] count.
#[cfg(test)]
fn body_reads() -> u64 {
    BODY_READS.with(|c| c.get())
}

/// Resets the current thread's [`BODY_READS`] count to `0`.
#[cfg(test)]
fn reset_body_reads() {
    BODY_READS.with(|c| c.set(0));
}

/// Counts bytes read from entry files by [`read_header_text`] on the
/// current thread, including the delimiter line but never anything past
/// it. Tests use this to prove header reads stay near the header's actual
/// size instead of the [`HEADER_READ_LIMIT`] safety bound.
#[cfg(test)]
thread_local! {
    static HEADER_BYTES_READ: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The current thread's [`HEADER_BYTES_READ`] count.
#[cfg(test)]
fn header_bytes_read() -> u64 {
    HEADER_BYTES_READ.with(|c| c.get())
}

/// Resets the current thread's [`HEADER_BYTES_READ`] count to `0`.
#[cfg(test)]
fn reset_header_bytes_read() {
    HEADER_BYTES_READ.with(|c| c.set(0));
}

/// Per-process sequence number, part of every entry's file name.
static SEQ: AtomicU64 = AtomicU64::new(0);

/// Why an entry was recorded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// The buffer was just written to disk.
    Saved,
    /// The buffer's text was about to be replaced by the file's on-disk
    /// text; the entry holds the outgoing buffer text.
    BeforeReload,
    /// The file's on-disk text was about to be thrown away by a Source
    /// Control discard or a diff-peek hunk revert.
    BeforeDiscard,
}

impl Reason {
    /// Token stored in the entry header.
    fn as_token(self) -> &'static str {
        match self {
            Reason::Saved => "saved",
            Reason::BeforeReload => "before-reload",
            Reason::BeforeDiscard => "before-discard",
        }
    }

    fn from_token(s: &str) -> Option<Self> {
        match s {
            "saved" => Some(Reason::Saved),
            "before-reload" => Some(Reason::BeforeReload),
            "before-discard" => Some(Reason::BeforeDiscard),
            _ => None,
        }
    }

    /// Human-readable label shown in the `:LocalHistory` picker.
    pub fn label(self) -> &'static str {
        match self {
            Reason::Saved => "saved",
            Reason::BeforeReload => "before reload",
            Reason::BeforeDiscard => "before discard",
        }
    }
}

/// What [`record`] needs to know, built from the `localhistory*` settings
/// by the engine and passed per call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalHistoryConfig {
    /// `'localhistory'`.
    pub enabled: bool,
    /// `'localhistorymaxentries'`: entries kept per file, oldest dropped
    /// first. `0` keeps none.
    pub max_entries: usize,
    /// `'localhistorymaxfilesize'` in bytes: larger contents are skipped.
    pub max_file_size: u64,
    /// Storage root, or `None` when no history may be written (see
    /// [`default_dir`]).
    pub dir: Option<PathBuf>,
}

impl LocalHistoryConfig {
    /// A config that never records anything.
    pub fn disabled() -> Self {
        Self {
            enabled: false,
            max_entries: 0,
            max_file_size: 0,
            dir: None,
        }
    }
}

/// One stored version of a file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The entry file on disk.
    pub file: PathBuf,
    /// The canonical path of the file this is a version of.
    pub original_path: PathBuf,
    pub reason: Reason,
    /// Milliseconds since the Unix epoch.
    pub timestamp_ms: u64,
    /// The body's byte length, from the header's `len: ` line. `None` for
    /// an entry written in the original format, which never recorded it;
    /// such an entry's body must be read to compare it for dedupe.
    content_len: Option<u64>,
    pid: u32,
    seq: u64,
}

/// The storage root under the vimcode config directory, or `None` when
/// writing there is not allowed: in `--lib` test builds unless the test
/// isolated its home with `paths::set_test_home`, and in integration-test
/// builds unless the process runs under an isolated `HOME`
/// (`VIMCODE_TEST_HOME_ISOLATED`). History never lands in a developer's
/// real config directory from a test.
pub fn default_dir() -> Option<PathBuf> {
    if cfg!(test) {
        crate::core::paths::test_home_override()?;
    } else {
        let unisolated_test_build = cfg!(feature = "test-build-guard")
            && std::env::var_os("VIMCODE_TEST_HOME_ISOLATED").is_none();
        if unisolated_test_build || crate::core::session::saves_suppressed() {
            return None;
        }
    }
    Some(crate::core::paths::vimcode_config_dir().join("local_history"))
}

/// The canonical form of `path` used as an entry key. Falls back to the
/// canonical parent joined with the file name when the file itself does
/// not exist (a deleted file, or one not yet saved), and to the absolute
/// path when even the parent cannot be resolved — so the same file gets
/// the same key whether or not it is currently on disk.
pub fn canonical_key(path: &Path) -> PathBuf {
    if let Ok(c) = path.canonicalize() {
        return c;
    }
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|d| d.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    };
    if let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) {
        if let Ok(p) = parent.canonicalize() {
            return p.join(name);
        }
    }
    abs
}

/// Directory holding the entries for `canonical` under `root`. Uses the
/// FNV-1a 64-bit hash `swap::swap_path_for` uses.
fn dir_for(root: &Path, canonical: &Path) -> PathBuf {
    let path_str = canonical.to_string_lossy();
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in path_str.bytes() {
        hash ^= byte as u64;
        hash = hash.wrapping_mul(0x00000100000001b3);
    }
    root.join(format!("{:016x}", hash))
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Record `content` as a new version of `path`.
///
/// Returns `Ok(true)` when an entry was written and `Ok(false)` when it was
/// skipped: history disabled or without a storage root, `content` larger
/// than the size limit, or `content` identical to the newest entry for
/// this file. After writing, entries beyond `max_entries` are deleted
/// oldest first.
pub fn record(
    cfg: &LocalHistoryConfig,
    path: &Path,
    content: &str,
    reason: Reason,
) -> io::Result<bool> {
    let Some(root) = cfg.dir.as_deref() else {
        return Ok(false);
    };
    if !cfg.enabled || cfg.max_entries == 0 || content.len() as u64 > cfg.max_file_size {
        return Ok(false);
    }
    let canonical = canonical_key(path);
    let dir = dir_for(root, &canonical);
    // One listing serves both the dedupe check and the cap below; an entry
    // a concurrent process adds after this point is caught on the next
    // call instead.
    let existing = list_in(&dir, &canonical);
    if let Some(newest) = existing.first() {
        // An original-format entry never recorded its length, so it must
        // still be read to compare; a current-format entry whose length
        // already differs can't be equal, so its body is never read.
        let lengths_could_match = match newest.content_len {
            Some(len) => len == content.len() as u64,
            None => true,
        };
        if lengths_could_match && read_content(&newest.file).as_deref() == Some(content) {
            return Ok(false);
        }
    }
    create_private_dir(root)?;
    create_private_dir(&dir)?;

    let ts = now_ms();
    let pid = std::process::id();
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let name = format!("{ts:013}-{pid}-{seq}");
    let final_path = dir.join(format!("{name}.{ENTRY_EXT}"));
    let tmp_path = dir.join(format!("{name}.tmp"));
    let write = (|| -> io::Result<()> {
        let mut f = create_private_file(&tmp_path)?;
        writeln!(f, "{MAGIC_V2}")?;
        writeln!(f, "path-hex: {}", encode_path_hex(&canonical))?;
        writeln!(f, "reason: {}", reason.as_token())?;
        writeln!(f, "time: {ts}")?;
        writeln!(f, "len: {}", content.len())?;
        writeln!(f, "---")?;
        f.write_all(content.as_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp_path, &final_path)
    })();
    if let Err(e) = write {
        let _ = fs::remove_file(&tmp_path);
        return Err(e);
    }

    // Enforce the cap over `existing` plus the entry just written, which is
    // always the newest. An entry a concurrent process added after
    // `existing` was listed is trimmed on that process's or the next call's
    // listing instead of this one.
    let keep_old = cfg.max_entries.saturating_sub(1);
    for old in existing.iter().skip(keep_old) {
        let _ = fs::remove_file(&old.file);
    }
    Ok(true)
}

/// Every stored version of `path` under `root`, newest first.
pub fn list(root: &Path, path: &Path) -> Vec<Entry> {
    let canonical = canonical_key(path);
    list_in(&dir_for(root, &canonical), &canonical)
}

fn list_in(dir: &Path, canonical: &Path) -> Vec<Entry> {
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut entries: Vec<Entry> = rd
        .flatten()
        .filter_map(|e| read_header(&e.path()))
        .filter(|e| e.original_path == canonical)
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse((e.timestamp_ms, e.pid, e.seq)));
    entries
}

/// Parse `<ms>-<pid>-<seq>` out of an entry file name.
fn parse_name(file: &Path) -> Option<(u64, u32, u64)> {
    if file.extension()?.to_str()? != ENTRY_EXT {
        return None;
    }
    let stem = file.file_stem()?.to_str()?;
    let mut parts = stem.splitn(3, '-');
    let ts = parts.next()?.parse().ok()?;
    let pid = parts.next()?.parse().ok()?;
    let seq = parts.next()?.parse().ok()?;
    Some((ts, pid, seq))
}

/// Read just the header of an entry file, without touching its body.
/// Reads line by line through a `BufReader` and stops as soon as it sees
/// the `---` delimiter line, so a normal entry costs a read of only its
/// header lines plus that delimiter line — never the body that follows.
/// Stops early with `None` once it has read [`HEADER_READ_LIMIT`] bytes
/// without finding the delimiter, bounding the cost of a corrupt or
/// truncated entry. Also `None` if the file can't be opened, reaches EOF
/// before the delimiter, or isn't valid UTF-8 up to the delimiter.
fn read_header_text(file: &Path) -> Option<String> {
    use std::io::{BufRead, Read};
    let f = fs::File::open(file).ok()?;
    // `take` caps *this* call's total read at `HEADER_READ_LIMIT`, so a
    // corrupt entry with no `\n` anywhere in its first bytes (which would
    // otherwise make a single `read_until` call consume the whole file)
    // still costs a bounded read.
    let mut reader = io::BufReader::new(f.take(HEADER_READ_LIMIT));
    let mut buf = Vec::new();
    loop {
        let line_start = buf.len();
        let n = reader.read_until(b'\n', &mut buf).ok()?;
        if n == 0 {
            // EOF (real, or the `take` bound) without ever seeing the
            // delimiter: truncated or corrupt entry.
            return None;
        }
        #[cfg(test)]
        HEADER_BYTES_READ.with(|c| c.set(c.get() + n as u64));
        if buf[line_start..] == b"---\n"[..] || buf[line_start..] == b"---"[..] {
            // The delimiter line itself, and the newline that precedes it
            // (already part of the previous header line), are not part of
            // the header text.
            buf.truncate(line_start.saturating_sub(1));
            return String::from_utf8(buf).ok();
        }
    }
}

fn read_header(file: &Path) -> Option<Entry> {
    let (_, pid, seq) = parse_name(file)?;
    let header = read_header_text(file)?;
    let mut lines = header.lines();
    let magic = lines.next()?;
    if magic != MAGIC_V1 && magic != MAGIC_V2 {
        return None;
    }
    let mut original_path = None;
    let mut reason = None;
    let mut timestamp_ms = None;
    let mut content_len = None;
    for line in lines {
        if let Some(v) = line.strip_prefix("path: ") {
            original_path = Some(PathBuf::from(v));
        } else if let Some(v) = line.strip_prefix("path-hex: ") {
            original_path = decode_path_hex(v);
        } else if let Some(v) = line.strip_prefix("reason: ") {
            reason = Reason::from_token(v);
        } else if let Some(v) = line.strip_prefix("time: ") {
            timestamp_ms = v.parse().ok();
        } else if let Some(v) = line.strip_prefix("len: ") {
            content_len = v.parse().ok();
        }
    }
    Some(Entry {
        file: file.to_path_buf(),
        original_path: original_path?,
        reason: reason?,
        timestamp_ms: timestamp_ms?,
        content_len,
        pid,
        seq,
    })
}

/// The stored text of an entry, or `None` if it can't be read.
pub fn read_content(entry_file: &Path) -> Option<String> {
    #[cfg(test)]
    BODY_READS.with(|c| c.set(c.get() + 1));
    let data = fs::read_to_string(entry_file).ok()?;
    let (header, body) = data.split_once("\n---\n")?;
    let magic = header.lines().next();
    (magic == Some(MAGIC_V1) || magic == Some(MAGIC_V2)).then(|| body.to_string())
}

/// Hex-encode `path`'s raw bytes losslessly: every path the OS allows,
/// including non-UTF-8 paths and paths containing a newline, round-trips
/// through [`decode_path_hex`].
fn encode_path_hex(path: &Path) -> String {
    hex_encode(&path_to_bytes(path))
}

/// Inverse of [`encode_path_hex`]. `None` for malformed hex or bytes that
/// can't be decoded on this platform.
fn decode_path_hex(s: &str) -> Option<PathBuf> {
    bytes_to_path(&hex_decode(s)?)
}

fn hex_encode(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

/// Inverse of [`hex_encode`]. `None` for anything that isn't lowercase or
/// uppercase hex of even length — never panics on malformed input.
fn hex_decode(s: &str) -> Option<Vec<u8>> {
    if !s.is_ascii() || !s.len().is_multiple_of(2) {
        return None;
    }
    s.as_bytes()
        .chunks_exact(2)
        .map(|c| u8::from_str_radix(std::str::from_utf8(c).ok()?, 16).ok())
        .collect()
}

/// The raw bytes of a path, in a platform-specific but fully specified and
/// lossless encoding (never the opaque, Rust-version-tied `OsStr` encoded
/// bytes): UTF-8-superset bytes on Unix, UTF-16-superset code units on
/// Windows. [`bytes_to_path`] is the exact inverse on the same platform.
#[cfg(unix)]
fn path_to_bytes(path: &Path) -> Vec<u8> {
    use std::os::unix::ffi::OsStrExt;
    path.as_os_str().as_bytes().to_vec()
}

#[cfg(unix)]
fn bytes_to_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
}

#[cfg(windows)]
fn path_to_bytes(path: &Path) -> Vec<u8> {
    use std::os::windows::ffi::OsStrExt;
    path.as_os_str()
        .encode_wide()
        .flat_map(|unit| unit.to_le_bytes())
        .collect()
}

#[cfg(windows)]
fn bytes_to_path(bytes: &[u8]) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    if !bytes.len().is_multiple_of(2) {
        return None;
    }
    let wide: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(PathBuf::from(std::ffi::OsString::from_wide(&wide)))
}

#[cfg(not(any(unix, windows)))]
fn path_to_bytes(path: &Path) -> Vec<u8> {
    path.to_string_lossy().into_owned().into_bytes()
}

#[cfg(not(any(unix, windows)))]
fn bytes_to_path(bytes: &[u8]) -> Option<PathBuf> {
    String::from_utf8(bytes.to_vec()).ok().map(PathBuf::from)
}

/// Delete every entry under `root` whose timestamp is older than `max_age`
/// relative to `now`, along with leftover temporary files of the same age
/// and directories left empty. Returns the number of entries removed.
pub fn cleanup_older_than(root: &Path, max_age: Duration, now: SystemTime) -> usize {
    let Ok(dirs) = fs::read_dir(root) else {
        return 0;
    };
    let now_ms = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    let cutoff = now_ms.saturating_sub(max_age.as_millis() as u64);
    let mut removed = 0;
    for dir in dirs.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        let Ok(files) = fs::read_dir(&dir) else {
            continue;
        };
        for file in files.flatten().map(|e| e.path()) {
            let old = match parse_name(&file) {
                Some((ts, _, _)) => ts < cutoff,
                None => {
                    file.extension().and_then(|e| e.to_str()) == Some("tmp")
                        && fs::metadata(&file)
                            .and_then(|m| m.modified())
                            .ok()
                            .and_then(|m| now.duration_since(m).ok())
                            .is_some_and(|age| age > max_age)
                }
            };
            if old && fs::remove_file(&file).is_ok() && parse_name(&file).is_some() {
                removed += 1;
            }
        }
        // Only succeeds when the directory is now empty.
        let _ = fs::remove_dir(&dir);
    }
    removed
}

/// Run [`cleanup_older_than`] with [`MAX_AGE`] on a background thread, so
/// startup never waits on it. Runs at most once per process.
pub fn spawn_cleanup(root: PathBuf) {
    static STARTED: std::sync::Once = std::sync::Once::new();
    let mut first = false;
    STARTED.call_once(|| first = true);
    if !first {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("local-history-cleanup".to_string())
        .spawn(move || {
            cleanup_older_than(&root, MAX_AGE, SystemTime::now());
        });
}

/// Format a millisecond Unix timestamp as `YYYY-MM-DD HH:MM:SS UTC`.
pub fn format_utc(timestamp_ms: u64) -> String {
    let secs = timestamp_ms / 1000;
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil-from-days (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    )
}

fn create_private_dir(dir: &Path) -> io::Result<()> {
    if dir.is_dir() {
        return Ok(());
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

fn create_private_file(path: &Path) -> io::Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    opts.open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(root: &Path) -> LocalHistoryConfig {
        LocalHistoryConfig {
            enabled: true,
            max_entries: 50,
            max_file_size: 256 * 1024,
            dir: Some(root.to_path_buf()),
        }
    }

    /// A fresh directory under the OS temp dir, removed on drop.
    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "vimcode-lh-{tag}-{}-{}-{n}",
                std::process::id(),
                SystemTime::now()
                    .duration_since(UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            Self(dir.canonicalize().unwrap())
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn setup() -> (TempDir, PathBuf, PathBuf) {
        let tmp = TempDir::new("unit");
        let root = tmp.path().join("history");
        let file = tmp.path().join("notes.txt");
        fs::write(&file, "x").unwrap();
        (tmp, root, file)
    }

    fn texts(root: &Path, file: &Path) -> Vec<String> {
        list(root, file)
            .iter()
            .map(|e| read_content(&e.file).unwrap())
            .collect()
    }

    #[test]
    fn record_and_list_newest_first_with_reason() {
        let (_t, root, file) = setup();
        assert!(record(&cfg(&root), &file, "one\n", Reason::Saved).unwrap());
        assert!(record(&cfg(&root), &file, "two\n", Reason::BeforeReload).unwrap());
        let entries = list(&root, &file);
        assert_eq!(entries.len(), 2);
        assert_eq!(read_content(&entries[0].file).unwrap(), "two\n");
        assert_eq!(entries[0].reason, Reason::BeforeReload);
        assert_eq!(entries[1].reason, Reason::Saved);
        assert_eq!(entries[0].original_path, canonical_key(&file));
    }

    #[test]
    fn before_discard_reason_round_trips_through_record_and_list() {
        let (_t, root, file) = setup();
        assert!(record(&cfg(&root), &file, "uncommitted\n", Reason::BeforeDiscard).unwrap());
        let entries = list(&root, &file);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].reason, Reason::BeforeDiscard);
        assert_eq!(entries[0].reason.label(), "before discard");
        assert_eq!(read_content(&entries[0].file).unwrap(), "uncommitted\n");
    }

    #[test]
    fn identical_content_to_newest_is_deduplicated() {
        let (_t, root, file) = setup();
        assert!(record(&cfg(&root), &file, "same", Reason::Saved).unwrap());
        assert!(!record(&cfg(&root), &file, "same", Reason::Saved).unwrap());
        assert!(record(&cfg(&root), &file, "other", Reason::Saved).unwrap());
        // Equal to an older entry but not the newest: still recorded.
        assert!(record(&cfg(&root), &file, "same", Reason::Saved).unwrap());
        assert_eq!(texts(&root, &file), vec!["same", "other", "same"]);
    }

    #[test]
    fn entry_cap_drops_oldest_first() {
        let (_t, root, file) = setup();
        let mut c = cfg(&root);
        c.max_entries = 3;
        for i in 0..5 {
            record(&c, &file, &format!("v{i}"), Reason::Saved).unwrap();
        }
        assert_eq!(texts(&root, &file), vec!["v4", "v3", "v2"]);
    }

    #[test]
    fn content_over_size_limit_is_skipped() {
        let (_t, root, file) = setup();
        let mut c = cfg(&root);
        c.max_file_size = 4;
        assert!(record(&c, &file, "1234", Reason::Saved).unwrap());
        assert!(!record(&c, &file, "12345", Reason::Saved).unwrap());
        assert_eq!(texts(&root, &file), vec!["1234"]);
    }

    #[test]
    fn disabled_or_rootless_config_records_nothing() {
        let (_t, root, file) = setup();
        let mut c = cfg(&root);
        c.enabled = false;
        assert!(!record(&c, &file, "a", Reason::Saved).unwrap());
        assert!(!record(&LocalHistoryConfig::disabled(), &file, "a", Reason::Saved).unwrap());
        assert!(!root.exists());
    }

    #[test]
    fn age_cleanup_removes_only_old_entries() {
        let (_t, root, file) = setup();
        record(&cfg(&root), &file, "old", Reason::Saved).unwrap();
        let other = file.with_file_name("other.txt");
        record(&cfg(&root), &other, "old other", Reason::Saved).unwrap();
        // Pretend 31 days have passed: every entry so far is old.
        let later = SystemTime::now() + Duration::from_secs(31 * 24 * 60 * 60);
        assert_eq!(cleanup_older_than(&root, MAX_AGE, later), 2);
        assert!(list(&root, &file).is_empty());
        // Emptied per-file directories are removed too.
        assert_eq!(fs::read_dir(&root).unwrap().count(), 0);

        record(&cfg(&root), &file, "fresh", Reason::Saved).unwrap();
        assert_eq!(cleanup_older_than(&root, MAX_AGE, SystemTime::now()), 0);
        assert_eq!(texts(&root, &file), vec!["fresh"]);
    }

    #[test]
    fn cleanup_of_missing_root_is_a_no_op() {
        let tmp = TempDir::new("missing");
        assert_eq!(
            cleanup_older_than(&tmp.path().join("nope"), MAX_AGE, SystemTime::now()),
            0
        );
    }

    #[test]
    fn unwritable_directory_returns_an_error_without_panicking() {
        let (tmp, _root, file) = setup();
        // A regular file where the storage root should be: no directory
        // can be created under it, on every platform.
        let blocker = tmp.path().join("blocker");
        fs::write(&blocker, "").unwrap();
        let c = cfg(&blocker.join("history"));
        assert!(record(&c, &file, "text", Reason::Saved).is_err());
        assert!(list(&blocker.join("history"), &file).is_empty());
    }

    #[test]
    fn concurrent_writers_for_the_same_file_keep_every_entry() {
        let (_t, root, file) = setup();
        let handles: Vec<_> = (0..8)
            .map(|i| {
                let c = cfg(&root);
                let file = file.clone();
                std::thread::spawn(move || {
                    for j in 0..5 {
                        record(&c, &file, &format!("w{i}-{j}"), Reason::Saved).unwrap();
                    }
                })
            })
            .collect();
        for h in handles {
            h.join().unwrap();
        }
        let mut got = texts(&root, &file);
        got.sort();
        let mut want: Vec<String> = (0..8)
            .flat_map(|i| (0..5).map(move |j| format!("w{i}-{j}")))
            .collect();
        want.sort();
        assert_eq!(got, want);
        // No temporary files are left behind.
        let dir = dir_for(&root, &canonical_key(&file));
        assert!(fs::read_dir(dir).unwrap().flatten().all(|e| e
            .path()
            .extension()
            .and_then(|x| x.to_str())
            == Some(ENTRY_EXT)));
    }

    #[test]
    fn entries_written_by_another_process_are_listed_in_time_order() {
        let (_t, root, file) = setup();
        record(&cfg(&root), &file, "mine", Reason::Saved).unwrap();
        // Hand-write an entry the way a second process (different PID)
        // would, stamped one second in the future.
        let canonical = canonical_key(&file);
        let dir = dir_for(&root, &canonical);
        let ts = now_ms() + 1000;
        fs::write(
            dir.join(format!("{ts:013}-4000000000-0.{ENTRY_EXT}")),
            format!(
                "{MAGIC_V1}\npath: {}\nreason: saved\ntime: {ts}\n---\ntheirs",
                canonical.display()
            ),
        )
        .unwrap();
        assert_eq!(texts(&root, &file), vec!["theirs", "mine"]);
    }

    #[test]
    fn hash_collision_entries_for_another_path_are_ignored() {
        let (_t, root, file) = setup();
        let canonical = canonical_key(&file);
        let dir = dir_for(&root, &canonical);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("0000000000001-1-0.{ENTRY_EXT}")),
            format!("{MAGIC_V1}\npath: /somewhere/else\nreason: saved\ntime: 1\n---\nforeign"),
        )
        .unwrap();
        assert!(list(&root, &file).is_empty());
        record(&cfg(&root), &file, "own", Reason::Saved).unwrap();
        assert_eq!(texts(&root, &file), vec!["own"]);
    }

    #[test]
    fn deleted_file_keeps_its_key_and_history() {
        let (_t, root, file) = setup();
        record(&cfg(&root), &file, "kept", Reason::Saved).unwrap();
        fs::remove_file(&file).unwrap();
        assert_eq!(texts(&root, &file), vec!["kept"]);
    }

    #[cfg(unix)]
    #[test]
    fn entries_are_readable_by_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let (_t, root, file) = setup();
        record(&cfg(&root), &file, "secret", Reason::Saved).unwrap();
        let entry = &list(&root, &file)[0];
        let mode = fs::metadata(&entry.file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        let dir_mode = fs::metadata(entry.file.parent().unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(dir_mode & 0o777, 0o700);
    }

    #[test]
    fn format_utc_renders_calendar_time() {
        assert_eq!(format_utc(0), "1970-01-01 00:00:00 UTC");
        assert_eq!(format_utc(1_709_210_096_000), "2024-02-29 12:34:56 UTC");
    }

    #[test]
    fn default_dir_is_none_without_test_home_isolation() {
        assert!(default_dir().is_none());
        let tmp = TempDir::new("home");
        let _g = crate::core::paths::set_test_home(tmp.path());
        assert!(default_dir().unwrap().starts_with(tmp.path()));
    }

    #[test]
    fn record_into_full_history_reads_no_bodies_except_newest_when_lengths_match() {
        let (_t, root, file) = setup();
        let c = cfg(&root);
        for i in 0..50 {
            record(&c, &file, &format!("entry-{i:02}"), Reason::Saved).unwrap();
        }
        assert_eq!(list(&root, &file).len(), 50);

        // A new length that can't match the newest entry's ("entry-49", 8
        // bytes): dedupe never opens the newest's body, and the 50 header
        // reads for the cap never touch any body either.
        reset_body_reads();
        reset_header_bytes_read();
        assert!(record(&c, &file, "a much longer new entry", Reason::Saved).unwrap());
        assert_eq!(
            body_reads(),
            0,
            "no entry body should be read when the newest entry's length \
             already rules out a dedupe match"
        );
        // Each of the 50 headers this call read is a few hundred bytes, not
        // the 16 KiB safety bound: a real over-read (reading well past the
        // delimiter into the body) would push this well past 50 KiB.
        assert!(
            header_bytes_read() < 50 * 1024,
            "listing must read only header bytes, not entry bodies; read {} bytes \
             across 50 headers",
            header_bytes_read()
        );
        assert_eq!(list(&root, &file).len(), 50, "the cap still applies");

        // Same length as the current newest entry but different text: only
        // that one body may be read, and only once, to rule out dedupe.
        let newest_len = read_content(&list(&root, &file)[0].file).unwrap().len();
        reset_body_reads();
        let same_len_text = "y".repeat(newest_len);
        assert_ne!(same_len_text, "a much longer new entry");
        assert!(record(&c, &file, &same_len_text, Reason::Saved).unwrap());
        assert_eq!(
            body_reads(),
            1,
            "only the newest entry's body may be read, and only once"
        );
    }

    #[test]
    fn read_header_does_not_read_past_the_delimiter_into_a_large_body() {
        let (_t, root, file) = setup();
        let canonical = canonical_key(&file);
        let dir = dir_for(&root, &canonical);
        fs::create_dir_all(&dir).unwrap();
        let entry = dir.join(format!("0000000000001-1-0.{ENTRY_EXT}"));
        let header = format!(
            "{MAGIC_V2}\npath-hex: {}\nreason: saved\ntime: 1\nlen: 200000\n---\n",
            encode_path_hex(&canonical)
        );
        let header_len = header.len() as u64;
        let mut data = header.into_bytes();
        data.extend(std::iter::repeat_n(b'z', 200_000));
        fs::write(&entry, &data).unwrap();

        reset_header_bytes_read();
        let found = read_header(&entry);
        assert!(found.is_some(), "a valid header must still be parsed");
        // The body is 200 KB; a bounded header read must land within a
        // buffer or two of the header's own length, nowhere near the body.
        assert!(
            header_bytes_read() < header_len + 8192,
            "read_header_text must stop at the delimiter, not read into the \
             200 KB body; read {} bytes for a {header_len}-byte header",
            header_bytes_read()
        );
    }

    #[test]
    fn read_header_on_a_newline_free_entry_stops_at_the_safety_bound() {
        let (_t, root, file) = setup();
        let canonical = canonical_key(&file);
        let dir = dir_for(&root, &canonical);
        fs::create_dir_all(&dir).unwrap();
        let entry = dir.join(format!("0000000000001-1-0.{ENTRY_EXT}"));
        // No `\n` anywhere: a single `read_until` call would otherwise read
        // the whole file in one go. `HEADER_READ_LIMIT` must still cap it.
        fs::write(&entry, vec![b'z'; (HEADER_READ_LIMIT * 4) as usize]).unwrap();

        reset_header_bytes_read();
        assert!(
            read_header(&entry).is_none(),
            "a header with no delimiter must be rejected, not parsed as text"
        );
        assert!(
            header_bytes_read() <= HEADER_READ_LIMIT,
            "a corrupt entry with no newlines must read at most \
             HEADER_READ_LIMIT bytes, not the whole file; read {}",
            header_bytes_read()
        );
    }

    #[test]
    fn path_containing_a_newline_round_trips_dedupe_and_cap() {
        let tmp = TempDir::new("newline");
        let root = tmp.path().join("history");
        let file = tmp.path().join("weird\nname.txt");
        fs::write(&file, "x").unwrap();
        let mut c = cfg(&root);
        c.max_entries = 2;

        assert!(record(&c, &file, "one", Reason::Saved).unwrap());
        assert!(
            !record(&c, &file, "one", Reason::Saved).unwrap(),
            "identical content must still be deduplicated for a newline path"
        );
        assert!(record(&c, &file, "two", Reason::Saved).unwrap());
        assert!(record(&c, &file, "three", Reason::Saved).unwrap());
        assert_eq!(
            texts(&root, &file),
            vec!["three", "two"],
            "the entry cap must still apply for a newline path"
        );
        for e in list(&root, &file) {
            assert_eq!(e.original_path, canonical_key(&file));
        }
    }

    #[cfg(unix)]
    #[test]
    fn non_utf8_path_round_trips_dedupe_and_cap() {
        use std::os::unix::ffi::OsStrExt;
        let tmp = TempDir::new("nonutf8");
        let root = tmp.path().join("history");
        let name = std::ffi::OsStr::from_bytes(b"bad-\xffname.txt");
        let file = tmp.path().join(name);
        #[cfg(target_os = "linux")]
        const EILSEQ: i32 = 84;
        #[cfg(not(target_os = "linux"))]
        const EILSEQ: i32 = 92;
        // Some filesystems (APFS on macOS) reject non-UTF-8 names with
        // EILSEQ; such a path cannot exist there, so there is nothing to test.
        match fs::write(&file, "x") {
            Ok(()) => {}
            Err(e) if e.raw_os_error() == Some(EILSEQ) => return,
            Err(e) => panic!("creating the non-UTF-8 file failed: {e}"),
        }
        let mut c = cfg(&root);
        c.max_entries = 2;

        assert!(record(&c, &file, "one", Reason::Saved).unwrap());
        assert!(
            !record(&c, &file, "one", Reason::Saved).unwrap(),
            "identical content must still be deduplicated for a non-UTF-8 path"
        );
        assert!(record(&c, &file, "two", Reason::Saved).unwrap());
        assert!(record(&c, &file, "three", Reason::Saved).unwrap());
        assert_eq!(
            texts(&root, &file),
            vec!["three", "two"],
            "the entry cap must still apply for a non-UTF-8 path"
        );
        for e in list(&root, &file) {
            assert_eq!(e.original_path, canonical_key(&file));
        }
    }

    #[test]
    fn v1_entry_is_still_listed_and_readable() {
        let (_t, root, file) = setup();
        let canonical = canonical_key(&file);
        let dir = dir_for(&root, &canonical);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(format!("0000000000002-1-0.{ENTRY_EXT}")),
            format!(
                "{MAGIC_V1}\npath: {}\nreason: saved\ntime: 2\n---\nold-format",
                canonical.display()
            ),
        )
        .unwrap();
        let entries = list(&root, &file);
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].reason, Reason::Saved);
        assert_eq!(read_content(&entries[0].file).unwrap(), "old-format");
    }

    #[test]
    fn truncated_and_malformed_entries_are_skipped() {
        let (_t, root, file) = setup();
        let canonical = canonical_key(&file);
        let dir = dir_for(&root, &canonical);
        fs::create_dir_all(&dir).unwrap();

        // Truncated: no `\n---\n` delimiter at all.
        fs::write(
            dir.join(format!("0000000000001-1-0.{ENTRY_EXT}")),
            format!(
                "{MAGIC_V2}\npath-hex: {}\nreason: saved\ntime: 1",
                encode_path_hex(&canonical)
            ),
        )
        .unwrap();

        // Malformed: a valid delimiter but an unrecognised magic line.
        fs::write(
            dir.join(format!("0000000000002-1-0.{ENTRY_EXT}")),
            "NOT_A_VALID_MAGIC\npath-hex: 00\nreason: saved\ntime: 2\n---\nbody",
        )
        .unwrap();

        // Non-UTF-8 bytes inside the header itself, ahead of the
        // delimiter.
        let mut bad = Vec::new();
        bad.extend_from_slice(MAGIC_V2.as_bytes());
        bad.extend_from_slice(b"\npath-hex: \xff\xfe\nreason: saved\ntime: 3\n---\nbody");
        fs::write(dir.join(format!("0000000000003-1-0.{ENTRY_EXT}")), bad).unwrap();

        assert!(
            list(&root, &file).is_empty(),
            "a truncated, malformed or non-UTF-8 entry must be skipped, not surfaced"
        );
        assert!(record(&cfg(&root), &file, "fresh", Reason::Saved).unwrap());
        assert_eq!(
            texts(&root, &file),
            vec!["fresh"],
            "a corrupt entry must not break recording or listing of valid ones"
        );
    }
}
