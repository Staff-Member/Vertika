//! Disk cache for downloaded page images and covers.
//!
//! Files are the original bytes exactly as downloaded, named by a hash of
//! their URL, under `<data dir>/cache`. Reading a file refreshes its time, and
//! the oldest files are removed when the cache grows past its size limit.

use std::fs;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

/// Default size limit of the cache.
pub const DEFAULT_LIMIT: u64 = 1024 * 1024 * 1024;

fn dir() -> &'static PathBuf {
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    DIR.get_or_init(|| {
        let d = crate::library::data_dir().join("cache");
        let _ = fs::create_dir_all(&d);
        d
    })
}

/// FNV-1a: stable across runs and Rust versions (unlike `DefaultHasher`).
pub fn hash(s: &str) -> String {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    format!("{h:016x}")
}

/// What a URL is cached under: the URL without the parameters that only
/// sign it (`X-Amz-*`, `X-Goog-*`). Sites that serve pages from S3-style
/// storage (Kodoku Studio) hand out links signed for half an hour, a new
/// signature each time, for the same image.
pub fn key_of(url: &str) -> std::borrow::Cow<'_, str> {
    let Some((base, query)) = url.split_once('?') else { return url.into() };
    let signing = |p: &&str| {
        let name = p.split('=').next().unwrap_or(p).to_ascii_lowercase();
        name.starts_with("x-amz-") || name.starts_with("x-goog-")
    };
    if !query.split('&').any(|p| signing(&p)) {
        return url.into();
    }
    let kept: Vec<&str> = query.split('&').filter(|p| !p.is_empty() && !signing(p)).collect();
    if kept.is_empty() { base.to_owned().into() } else { format!("{base}?{}", kept.join("&")).into() }
}

fn file_of(url: &str) -> PathBuf {
    dir().join(hash(&key_of(url)))
}

pub fn cached_path(url: &str) -> Option<PathBuf> {
    let path = file_of(url);
    path.is_file().then_some(path)
}

pub fn get(url: &str) -> Option<Vec<u8>> {
    let path = file_of(url);
    let bytes = fs::read(&path).ok()?;
    // Refresh mtime lazily (at most once per hour) to avoid write-open
    // contention with concurrent renames and Windows AV re-scans.
    let stale = fs::metadata(&path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age > std::time::Duration::from_secs(3600));
    if stale && let Ok(f) = fs::File::options().write(true).open(&path) {
        let _ = f.set_modified(SystemTime::now());
    }
    Some(bytes)
}

/// The cached copy of `url` if it was stored within `max_age` (reading it
/// doesn't make it count as newer).
pub fn get_recent(url: &str, max_age: std::time::Duration) -> Option<Vec<u8>> {
    let path = file_of(url);
    let age = fs::metadata(&path).ok()?.modified().ok()?.elapsed().ok()?;
    if age > max_age {
        return None;
    }
    fs::read(path).ok()
}

pub fn remove(url: &str) {
    let _ = fs::remove_file(file_of(url));
}

pub fn put(url: &str, bytes: &[u8]) {
    // Write then rename, so a half-written file is never read back.
    // Use a unique temp name so concurrent writers don't clobber each other.
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = file_of(url);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("part.{}.{seq}", std::process::id()));
    if fs::write(&tmp, bytes).is_ok() {
        if fs::rename(&tmp, &path).is_err() {
            let _ = fs::remove_file(&tmp);
        }
    } else {
        let _ = fs::remove_file(&tmp);
    }
}

/// The cached copy of `url`, else `download`'s result, which is cached.
/// One download per URL at a time: a second caller waits for the first
/// and reads its copy (the page opening a chapter starts downloading is
/// the one the reader asks for next).
pub fn fetch(url: &str, download: impl FnOnce() -> std::io::Result<Vec<u8>>) -> std::io::Result<Vec<u8>> {
    let asked = std::time::Instant::now();
    if let Some(bytes) = get(url) {
        crate::open_log::took(asked, || format!("cache hit {} ({})", crate::open_log::short_url(url), crate::open_log::size(bytes.len())));
        return Ok(bytes);
    }
    static IN_FLIGHT: Mutex<Vec<(String, Arc<Mutex<()>>)>> = Mutex::new(Vec::new());
    let lock = {
        let mut list = IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner());
        let key = key_of(url);
        match list.iter().find(|(u, _)| *u == key) {
            Some((_, l)) => l.clone(),
            None => {
                let l = Arc::new(Mutex::new(()));
                list.push((key.into_owned(), l.clone()));
                l
            }
        }
    };
    let result = {
        let waiting = std::time::Instant::now();
        let _turn = lock.lock().unwrap_or_else(|e| e.into_inner());
        match get(url) {
            Some(bytes) => {
                crate::open_log::took(waiting, || {
                    format!("waited for another thread's download of {} ({})", crate::open_log::short_url(url), crate::open_log::size(bytes.len()))
                });
                Ok(bytes)
            }
            None => download().inspect(|bytes| put(url, bytes)),
        }
    };
    IN_FLIGHT.lock().unwrap_or_else(|e| e.into_inner()).retain(|(_, l)| !Arc::ptr_eq(l, &lock) || Arc::strong_count(l) > 2);
    result
}

/// Removes the least recently used files until the cache fits in `limit`.
pub fn prune(limit: u64) {
    let Ok(rd) = fs::read_dir(dir()) else { return };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = rd
        .filter_map(|e| e.ok())
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            m.is_file().then(|| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort_by_key(|f| f.0);
    for (_, len, path) in files {
        if total <= limit {
            break;
        }
        if fs::remove_file(&path).is_ok() {
            total -= len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::key_of;

    #[test]
    fn signed_links_share_a_key() {
        let a = "https://kodokustudio.com/kodoku-chapters/x/000046.webp?X-Amz-Expires=1800&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Date=20261107T224753Z&X-Amz-Signature=1c35";
        let b = "https://kodokustudio.com/kodoku-chapters/x/000046.webp?X-Amz-Expires=1800&X-Amz-Algorithm=AWS4-HMAC-SHA256&X-Amz-Date=20261107T200000Z&X-Amz-Signature=99aa";
        assert_eq!(key_of(a), "https://kodokustudio.com/kodoku-chapters/x/000046.webp");
        assert_eq!(key_of(a), key_of(b));
        assert_eq!(key_of("https://a.b/p.jpg?v=2&X-Amz-Date=1"), "https://a.b/p.jpg?v=2");
        // Other query parameters may name a different image: kept as is.
        assert_eq!(key_of("https://a.b/p.php?id=7"), "https://a.b/p.php?id=7");
        assert_eq!(key_of("https://a.b/p.jpg"), "https://a.b/p.jpg");
    }
}
