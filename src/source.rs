//! Chapter sources: a folder of images, an archive (CBZ/ZIP, CBR/RAR,
//! CB7/7z), or a chapter of an online source.
//!
//! Opening a chapter only reads image *headers* to learn each page's intrinsic
//! size, so the strip layout is final before anything is decoded. Online
//! chapters use the sizes the site reports, or else fetch just the first bytes
//! of each image.

use std::cmp::Ordering;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;

use crate::cache;
use crate::open_log;
use crate::downloads;
use crate::sources::{self, PageRef, Source};

const IMAGE_EXTS: &[&str] = &["jpg", "jpeg", "png", "webp", "gif", "bmp", "avif", "jxl"];
const ARCHIVE_EXTS: &[&str] = &["cbz", "zip", "cbr", "rar", "cb7", "7z"];

/// Bytes read from an archive entry or online page when probing its
/// dimensions. Large EXIF blocks can push a JPEG's SOF marker further out;
/// an archive entry is then read whole.
const PROBE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Debug)]
pub struct PageInfo {
    pub name: String,
    pub width: u32,
    /// A placeholder when the header could not be parsed; corrected after
    /// the page is decoded.
    pub height: u32,
    /// False while the size is a guess (an online page not probed yet).
    pub known: bool,
}

enum Backing {
    Folder(Vec<PathBuf>),
    Archive {
        archive: Mutex<zip::ZipArchive<BufReader<File>>>,
        entries: Vec<usize>,
    },
    /// RAR and 7z pages, unpacked when the chapter opens: neither format
    /// reads single entries cheaply (7z is usually one solid stream).
    Unpacked(Vec<Vec<u8>>),
    Remote {
        source: Arc<dyn Source>,
        /// The chapter's key on its source.
        key: String,
        /// The page links; replaced by a fresh list when they stop working
        /// (see `relist`).
        urls: RwLock<Vec<String>>,
        /// The cache key of the page list (see `kept_page_list`).
        list_key: String,
        /// Whether the page list was a kept one.
        kept: bool,
        /// When the page list was last fetched again.
        relisted: Mutex<Option<Instant>>,
    },
    /// A downloaded online chapter: its files, and the page URLs (to undo
    /// scrambling).
    Downloaded {
        source: Arc<dyn Source>,
        files: Vec<PathBuf>,
        urls: Vec<String>,
    },
}

pub struct Chapter {
    pub path: PathBuf,
    pub title: String,
    pub pages: Vec<PageInfo>,
    backing: Backing,
    /// The recording of this chapter's opening, while it goes on (see
    /// `open_log`): the decode workers add to it.
    pub log: Option<Arc<open_log::Recorder>>,
}

fn has_ext(name: &str, exts: &[&str]) -> bool {
    Path::new(name)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| exts.iter().any(|x| e.eq_ignore_ascii_case(x)))
}

pub fn is_image(name: &str) -> bool {
    has_ext(name, IMAGE_EXTS)
}

pub fn is_archive(name: &str) -> bool {
    has_ext(name, ARCHIVE_EXTS)
}

impl Chapter {
    /// Opens a folder, an archive, or a single image (which opens its folder).
    /// Returns the chapter and the page index to start at.
    pub fn open(path: &Path) -> Result<(Chapter, usize), String> {
        Self::open_at(path, 0)
    }

    /// `open`, for a reader that will show page `first` first (past the end:
    /// the last page). An online chapter starts downloading that page at
    /// once, while the rest of the opening goes on.
    pub fn open_at(path: &Path, first: usize) -> Result<(Chapter, usize), String> {
        let asked = Instant::now();
        let opened = Self::open_any(path, first);
        open_log::took(asked, || match &opened {
            Ok((c, _)) => format!("opened the {}: {} pages", c.kind(), c.pages.len()),
            Err(e) => format!("couldn't open it: {e}"),
        });
        let (mut chapter, start) = opened?;
        chapter.log = open_log::current();
        // The reader needs at least one page (a site may list none for a
        // removed or locked chapter).
        if chapter.pages.is_empty() {
            return Err(format!("No pages in {}", chapter.title));
        }
        Ok((chapter, start))
    }

    fn open_any(path: &Path, first: usize) -> Result<(Chapter, usize), String> {
        let name = path.to_string_lossy();
        if let Some((source, key)) = sources::parse_path(&name) {
            match downloads::manifest(&name) {
                Some((downloads::Stored::Folder(dir), m)) => return Ok((Self::open_downloaded(path, source, &key, &dir, m), 0)),
                // Its pages are saved as shown, so it reads like any CBZ
                // (under the chapter's library path, for its progress).
                Some((downloads::Stored::Cbz(file), _)) => {
                    if let Ok(mut c) = Self::open_archive(&file) {
                        c.path = path.to_path_buf();
                        c.title = key.rsplit('/').next().unwrap_or(&key).to_owned();
                        return Ok((c, 0));
                    }
                }
                None => {}
            }
            Ok((Self::open_remote(path, source, &key, first)?, 0))
        } else if path.is_dir() {
            Ok((Self::open_folder(path)?, 0))
        } else if is_archive(&name) {
            // By content, not name: a .cbr is often a renamed ZIP.
            let chapter = match archive_kind(path) {
                ArchiveKind::Rar => Self::open_unpacked(path, unpack_rar(path)?)?,
                ArchiveKind::SevenZip => Self::open_unpacked(path, unpack_7z(path)?)?,
                ArchiveKind::Zip => Self::open_archive(path)?,
            };
            Ok((chapter, 0))
        } else if is_image(&name) {
            let dir = path.parent().ok_or("image has no parent folder")?;
            let chapter = Self::open_folder(dir)?;
            let start = chapter
                .pages
                .iter()
                .position(|p| Some(p.name.as_str()) == path.file_name().and_then(|n| n.to_str()))
                .unwrap_or(0);
            Ok((chapter, start))
        } else {
            Err(format!(
                "Not a folder, archive or image: {}",
                path.display()
            ))
        }
    }

    fn open_folder(dir: &Path) -> Result<Chapter, String> {
        let mut files: Vec<PathBuf> = fs::read_dir(dir)
            .map_err(|e| format!("{}: {e}", dir.display()))?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| p.is_file() && is_image(&p.to_string_lossy()))
            .collect();
        if files.is_empty() {
            return Err(format!("No images in {}", dir.display()));
        }
        files.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
        let pages = files
            .iter()
            .map(|p| {
                let name = p
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let size = imagesize::size(p).ok();
                page_info(name, size)
            })
            .collect();
        Ok(Chapter {
            path: dir.to_path_buf(),
            title: title_of(dir),
            pages,
            backing: Backing::Folder(files),
            log: None,
        })
    }

    fn open_archive(path: &Path) -> Result<Chapter, String> {
        let file = File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut archive = zip::ZipArchive::new(BufReader::new(file))
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let mut entries: Vec<(String, usize)> = (0..archive.len())
            .filter_map(|i| {
                let f = archive.by_index_raw(i).ok()?;
                let name = f.name().ok()?.into_owned();
                (f.is_file() && is_image(&name)).then_some((name, i))
            })
            .collect();
        if entries.is_empty() {
            return Err(format!("No images in {}", path.display()));
        }
        entries.sort_by(|a, b| natural_cmp(&a.0, &b.0));
        let mut pages = Vec::with_capacity(entries.len());
        for (name, i) in &entries {
            let mut probe = Vec::new();
            let mut f = archive.by_index(*i).map_err(|e| e.to_string())?;
            // Most headers are in the first few kB; read further only when
            // the size isn't there yet.
            let mut size = None;
            for limit in [4 * 1024, PROBE_BYTES, u64::MAX] {
                let _ = (&mut f).take(limit - probe.len() as u64).read_to_end(&mut probe);
                size = imagesize::blob_size(&probe).ok();
                if size.is_some() || (probe.len() as u64) < limit {
                    break;
                }
            }
            let short = name.rsplit('/').next().unwrap_or(name).to_owned();
            pages.push(page_info(short, size));
        }
        Ok(Chapter {
            path: path.to_path_buf(),
            title: title_of(path),
            pages,
            backing: Backing::Archive {
                archive: Mutex::new(archive),
                entries: entries.into_iter().map(|(_, i)| i).collect(),
            },
            log: None,
        })
    }

    /// A chapter from pages already unpacked, as (name in the archive, bytes).
    fn open_unpacked(path: &Path, mut entries: Vec<(String, Vec<u8>)>) -> Result<Chapter, String> {
        entries.retain(|(name, _)| is_image(name));
        if entries.is_empty() {
            return Err(format!("No images in {}", path.display()));
        }
        entries.sort_by(|a, b| natural_cmp(&a.0, &b.0));
        let pages = entries
            .iter()
            .map(|(name, bytes)| {
                let short = name.rsplit(['/', '\\']).next().unwrap_or(name).to_owned();
                page_info(short, imagesize::blob_size(bytes).ok())
            })
            .collect();
        Ok(Chapter {
            path: path.to_path_buf(),
            title: title_of(path),
            pages,
            backing: Backing::Unpacked(entries.into_iter().map(|(_, b)| b).collect()),
            log: None,
        })
    }

    /// Fetches an online chapter's page list (blocking: call it off the UI
    /// thread). Page `first` starts downloading in the background right
    /// away, as the reader needs it next. Pages the site gives no size for
    /// are probed only next to it (not page 1, where series often put a
    /// banner) while it downloads; the rest get the most common size as a
    /// guess, and `probe_size` fills them in afterwards.
    fn open_remote(path: &Path, source: Arc<dyn Source>, key: &str, first: usize) -> Result<Chapter, String> {
        let list_key = format!("pages:{}", path.to_string_lossy());
        // A chapter being got ready may be clicked meanwhile: the click then
        // uses the list already on its way.
        let _turn = ListTurn::take(&list_key);
        let kept = kept_page_list(&list_key);
        let from_kept = kept.is_some();
        let refs = match kept {
            Some(refs) => {
                open_log::note(|| format!("page list kept from an earlier opening ({} pages)", refs.len()));
                refs
            }
            None => {
                let asked = Instant::now();
                let refs = source.pages(key).map_err(|e| e.to_string());
                if refs.is_ok() {
                    crate::health::resolve(source.name());
                }
                open_log::took(asked, || match &refs {
                    Ok(r) => format!("page list from {}: {} pages, {} with sizes", source.name(), r.len(), r.iter().filter(|p| p.size.is_some()).count()),
                    Err(e) => format!("page list from {} failed: {e}", source.name()),
                });
                refs?
            }
        };
        let mut pages: Vec<PageInfo> = refs
            .iter()
            .map(|r| {
                let name = r.url.rsplit('/').next().unwrap_or(&r.url).to_owned();
                page_info(name, r.size.map(|(w, h)| imagesize::ImageSize { width: w as usize, height: h as usize }))
            })
            .collect();
        let chapter_title = key.rsplit('/').next().unwrap_or(key).to_owned();
        let mut chapter = Chapter {
            path: path.to_path_buf(),
            title: chapter_title,
            pages: Vec::new(),
            backing: Backing::Remote {
                source,
                key: key.to_owned(),
                urls: RwLock::new(refs.into_iter().map(|r| crate::net::sanitize_url(&r.url)).collect()),
                list_key: list_key.clone(),
                kept: from_kept,
                relisted: Mutex::new(None),
            },
            log: None,
        };
        let first = first.min(pages.len().saturating_sub(1));
        if let Backing::Remote { source, urls, .. } = &chapter.backing {
            let urls = urls.read().unwrap();
            let mut prefetch = vec![first];
            if first + 1 < urls.len() {
                prefetch.push(first + 1);
            } else if first > 0 {
                // Opened at the last page: the one above is next on screen.
                prefetch.push(first - 1);
            }
            for p in prefetch {
                if let Some(url) = urls.get(p) {
                    let (source, url) = (source.clone(), url.clone());
                    let log = open_log::current();
                    let _ = std::thread::Builder::new().name("first page".into()).spawn(move || {
                        let _in = log.as_ref().map(|l| l.enter());
                        let asked = Instant::now();
                        let got = cache::fetch(&url, || source.image(&url, None).map_err(io::Error::other));
                        open_log::took(asked, || match &got {
                            Ok(b) => format!("page {p} ready to decode ({})", open_log::size(b.len())),
                            Err(e) => format!("page {p} failed: {e}"),
                        });
                    });
                }
            }
        }
        if let Backing::Remote { urls, kept: false, .. } = &chapter.backing {
            keep_page_list(&list_key, urls.read().unwrap().iter().zip(&pages).map(|(url, p)| (url.as_str(), p.known.then_some((p.width, p.height)))));
        }
        if let Some((w, h)) = typical_size(&pages) {
            for p in pages.iter_mut().filter(|p| !p.known) {
                (p.width, p.height) = (w, h);
            }
        }
        chapter.pages = pages;
        Ok(chapter)
    }

    fn open_downloaded(path: &Path, source: Arc<dyn Source>, key: &str, dir: &Path, m: downloads::Manifest) -> Chapter {
        let files = downloads::files(dir, &m);
        let pages = m
            .pages
            .iter()
            .map(|p| PageInfo { name: p.file.clone(), width: p.width.max(1), height: p.height.max(1), known: true })
            .collect();
        Chapter {
            path: path.to_path_buf(),
            title: key.rsplit('/').next().unwrap_or(key).to_owned(),
            pages,
            // Pages saved as shown need no unscrambling (no link to go by).
            backing: Backing::Downloaded {
                source,
                files,
                urls: m.pages.into_iter().map(|p| if p.plain { String::new() } else { p.url }).collect(),
            },
            log: None,
        }
    }

    /// Fetches an online chapter's page list again after page `index`'s link
    /// `failed` was refused: the page's new link, if it changed. Once a
    /// minute at most; a thread that finds the list already replaced since
    /// its link failed just takes the new link.
    fn relist(&self, failed: &str, index: usize) -> Option<String> {
        let Backing::Remote { source, key, urls, list_key, relisted, .. } = &self.backing else { return None };
        let mut last = relisted.lock().unwrap_or_else(|e| e.into_inner());
        let current = urls.read().unwrap().get(index)?.clone();
        if current != failed {
            return Some(current);
        }
        if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(60)) {
            return None;
        }
        let asked = Instant::now();
        let refs = source.pages(key);
        if refs.is_ok() {
            *last = Some(Instant::now());
            crate::health::resolve(source.name());
        }
        let log = |text: String| {
            crate::app::trace(format_args!("{}: {text}", self.path.display()));
            if let Some(l) = &self.log {
                l.took(asked, text);
            }
        };
        let refs = match refs {
            Ok(r) if r.len() == self.pages.len() => r,
            Ok(r) => {
                // Pages added or removed: the open chapter can't take the new
                // list, the next opening will.
                cache::remove(list_key);
                log(format!("page {index}'s link was refused; the site's page list now has {} pages, not {}", r.len(), self.pages.len()));
                return None;
            }
            Err(e) => {
                cache::remove(list_key);
                log(format!("page {index}'s link was refused; fetching the page list again failed: {e}"));
                return None;
            }
        };
        let fresh: Vec<String> = refs.iter().map(|r| crate::net::sanitize_url(&r.url)).collect();
        keep_page_list(list_key, fresh.iter().zip(&self.pages).map(|(url, p)| (url.as_str(), p.known.then_some((p.width, p.height)))));
        let new = fresh[index].clone();
        *urls.write().unwrap() = fresh;
        log(format!("page {index}'s link was refused: fetched the page list again"));
        (new != failed).then_some(new)
    }

    /// Reads just enough of an online page to learn its size.
    pub fn probe_size(&self, index: usize) -> Option<(u32, u32)> {
        let Backing::Remote { source, urls, .. } = &self.backing else { return None };
        let url = urls.read().unwrap().get(index)?.clone();
        let url = &url;
        if let Some(path) = cache::cached_path(url) {
            open_log::note(|| format!("size of page {index} from the cached page"));
            let s = imagesize::size(&path).ok()?;
            return (s.width > 0 && s.height > 0).then_some((s.width as u32, s.height as u32));
        }
        let head = source.image(url, Some(PROBE_BYTES)).ok()?;
        let s = imagesize::blob_size(&head).ok()?;
        (s.width > 0 && s.height > 0).then_some((s.width as u32, s.height as u32))
    }

    /// Removes a remote page from the disk cache (e.g. after a corrupt or
    /// non-image HTTP 200 response failed to decode) so retries can re-fetch.
    pub fn evict_cached_page(&self, index: usize) {
        if let Backing::Remote { urls, .. } = &self.backing
            && let Some(url) = urls.read().unwrap().get(index)
        {
            cache::remove(url);
        }
    }

    /// Whether the page's site sends it scrambled (see `fix_page`).
    pub fn is_scrambled(&self, index: usize) -> bool {
        match &self.backing {
            Backing::Remote { source, urls, .. } => source.is_scrambled(&urls.read().unwrap()[index]),
            Backing::Downloaded { source, urls, .. } => source.is_scrambled(&urls[index]),
            _ => false,
        }
    }

    /// Undoes any scrambling the page's site applies (after decoding).
    pub fn fix_page(&self, index: usize, img: image::RgbaImage) -> image::RgbaImage {
        match &self.backing {
            Backing::Remote { source, urls, .. } => {
                let url = urls.read().unwrap()[index].clone();
                source.unscramble(&url, img)
            }
            Backing::Downloaded { source, urls, .. } => source.unscramble(&urls[index], img),
            _ => img,
        }
    }

    /// What kind of chapter it is, for the chapter-open log.
    pub fn kind(&self) -> &'static str {
        match &self.backing {
            Backing::Folder(_) => "folder",
            Backing::Archive { .. } => "ZIP archive",
            Backing::Unpacked(_) => "RAR/7z archive",
            Backing::Remote { kept: true, .. } => "online chapter (kept page list)",
            Backing::Remote { .. } => "online chapter",
            Backing::Downloaded { .. } => "downloaded chapter",
        }
    }

    /// Whether a library path is an online chapter (opening it downloads).
    pub fn is_remote_path(path: &Path) -> bool {
        sources::parse_path(&path.to_string_lossy()).is_some()
    }

    /// Reads the original, compressed bytes of a page. Never modifies anything.
    pub fn read_page(&self, index: usize) -> io::Result<Vec<u8>> {
        match &self.backing {
            Backing::Folder(files) | Backing::Downloaded { files, .. } => fs::read(&files[index]),
            Backing::Archive { archive, entries } => {
                let mut archive = archive.lock().unwrap_or_else(|e| e.into_inner());
                let mut f = archive.by_index(entries[index]).map_err(io::Error::other)?;
                let mut buf = Vec::with_capacity((f.size().min(16 * 1024 * 1024)) as usize);
                f.read_to_end(&mut buf)?;
                Ok(buf)
            }
            Backing::Unpacked(pages) => Ok(pages[index].clone()),
            Backing::Remote { source, urls, list_key, kept, .. } => {
                let url = urls.read().unwrap()[index].clone();
                let mut refused = false;
                let bytes = cache::fetch(&url, || {
                    source.image(&url, None).map_err(|e| {
                        refused = matches!(e, crate::net::NetError::Status(401 | 403 | 404 | 410, _));
                        io::Error::other(e)
                    })
                });
                if !refused {
                    if bytes.is_err() && *kept {
                        // The kept page list may be out of date: the next
                        // open fetches it again.
                        cache::remove(list_key);
                    }
                    return bytes;
                }
                // Links that stopped working: some sites sign them for a
                // short while only (Kodoku Studio, half an hour), and a kept
                // page list or a long read outlasts that. One fresh list
                // serves every page of the chapter.
                match self.relist(&url, index) {
                    Some(fresh) => cache::fetch(&fresh, || source.image(&fresh, None).map_err(io::Error::other)),
                    None => bytes,
                }
            }
        }
    }
}

enum ArchiveKind {
    Zip,
    Rar,
    SevenZip,
}

/// What an archive really is, from its first bytes (ZIP when unsure).
fn archive_kind(path: &Path) -> ArchiveKind {
    let mut head = [0u8; 6];
    let _ = File::open(path).and_then(|mut f| f.read_exact(&mut head));
    if head.starts_with(b"Rar!") {
        ArchiveKind::Rar
    } else if head == [b'7', b'z', 0xBC, 0xAF, 0x27, 0x1C] {
        ArchiveKind::SevenZip
    } else {
        ArchiveKind::Zip
    }
}

/// The image files in a RAR archive (every RAR version, through the
/// pure-Rust `rars`; encrypted archives aren't read).
fn unpack_rar(path: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let err = |e: rars::Error| format!("{}: {e}", path.display());
    let archive = rars::ArchiveReader::read_path(path).map_err(err)?;
    let mut names = std::collections::HashMap::new();
    for (i, m) in archive.members().enumerate() {
        let name = m.meta.name_lossy();
        if !m.meta.is_directory && !m.meta.is_encrypted && is_image(&name) {
            names.insert(i, name);
        }
    }
    let mut indices: Vec<usize> = names.keys().copied().collect();
    indices.sort_unstable();
    let mut out = Vec::with_capacity(indices.len());
    // One pass in archive order, so a solid archive is decoded once.
    for item in archive.read_members_iter(&indices, rars::ArchiveReadOptions::default()).map_err(err)? {
        let (i, bytes) = item.map_err(err)?;
        if let Some(name) = names.remove(&i) {
            out.push((name, bytes));
        }
    }
    Ok(out)
}

/// The image files in a 7z archive.
fn unpack_7z(path: &Path) -> Result<Vec<(String, Vec<u8>)>, String> {
    let err = |e: sevenz_rust2::Error| format!("{}: {e}", path.display());
    let mut reader = sevenz_rust2::ArchiveReader::open(path, sevenz_rust2::Password::empty()).map_err(err)?;
    let mut out = Vec::new();
    reader
        .for_each_entries(|entry, data| {
            if !entry.is_directory && is_image(&entry.name) {
                let mut bytes = Vec::with_capacity((entry.size.min(16 * 1024 * 1024)) as usize);
                data.read_to_end(&mut bytes)?;
                out.push((entry.name.clone(), bytes));
            } else {
                io::copy(data, &mut io::sink())?;
            }
            Ok(true)
        })
        .map_err(err)?;
    Ok(out)
}

/// How long an online chapter's page list is reused: reopening a chapter
/// (where it was left, at start-up) then needs nothing from the site when
/// its pages are in the cache.
const PAGE_LIST_AGE: std::time::Duration = std::time::Duration::from_secs(12 * 3600);

/// The page lists being fetched: one fetch per chapter at a time.
static LISTING: Mutex<Vec<String>> = Mutex::new(Vec::new());
static LISTED: std::sync::Condvar = std::sync::Condvar::new();

/// Held while a chapter's page list is looked up, fetched and kept.
struct ListTurn(String);

impl ListTurn {
    /// Waits for another thread's fetch of the same list.
    fn take(key: &str) -> Self {
        let list = LISTING.lock().unwrap_or_else(|e| e.into_inner());
        let mut list = LISTED.wait_while(list, |l| l.iter().any(|k| k == key)).unwrap_or_else(|e| e.into_inner());
        list.push(key.to_owned());
        ListTurn(key.to_owned())
    }
}

impl Drop for ListTurn {
    fn drop(&mut self) {
        LISTING.lock().unwrap_or_else(|e| e.into_inner()).retain(|k| *k != self.0);
        LISTED.notify_all();
    }
}

/// A page list fetched within `PAGE_LIST_AGE`, kept by `keep_page_list`.
fn kept_page_list(key: &str) -> Option<Vec<PageRef>> {
    let text = String::from_utf8(cache::get_recent(key, PAGE_LIST_AGE)?).ok()?;
    let refs: Option<Vec<PageRef>> = text
        .lines()
        .map(|line| {
            let mut f = line.splitn(3, '\t');
            let (w, h): (u32, u32) = (f.next()?.parse().ok()?, f.next()?.parse().ok()?);
            Some(PageRef { size: (w > 0 && h > 0).then_some((w, h)), url: crate::net::sanitize_url(f.next()?) })
        })
        .collect();
    refs.filter(|r| !r.is_empty())
}

/// One page per line: width, height (0 when not known), URL.
fn keep_page_list<'a>(key: &str, pages: impl Iterator<Item = (&'a str, Option<(u32, u32)>)>) {
    let text: String = pages
        .map(|(url, size)| {
            let (w, h) = size.unwrap_or((0, 0));
            format!("{w}\t{h}\t{url}\n")
        })
        .collect();
    cache::put(key, text.as_bytes());
}

/// The most common known page size: most pages of a chapter share one,
/// while banners and credits pages are the odd ones out.
fn typical_size(pages: &[PageInfo]) -> Option<(u32, u32)> {
    let mut counts: Vec<((u32, u32), usize)> = Vec::new();
    for p in pages.iter().filter(|p| p.known) {
        match counts.iter_mut().find(|(s, _)| *s == (p.width, p.height)) {
            Some((_, n)) => *n += 1,
            None => counts.push(((p.width, p.height), 1)),
        }
    }
    // Ties go to the later size: a banner is usually first.
    // (`max_by_key` keeps the last of equal counts.)
    counts.iter().max_by_key(|(_, n)| *n).map(|(s, _)| *s)
}

fn page_info(name: String, size: Option<imagesize::ImageSize>) -> PageInfo {
    match size {
        Some(s) if s.width > 0 && s.height > 0 => PageInfo {
            name,
            width: s.width as u32,
            height: s.height as u32,
            known: true,
        },
        _ => PageInfo {
            name,
            width: 800,
            height: 1200,
            known: false,
        },
    }
}

fn title_of(path: &Path) -> String {
    let stem = path
        .file_stem()
        .unwrap_or(path.as_os_str())
        .to_string_lossy();
    match path.parent().and_then(|p| p.file_name()) {
        Some(series) => format!("{} / {stem}", series.to_string_lossy()),
        None => stem.into_owned(),
    }
}

/// Previous and next chapters next to `path`: sibling folders that contain
/// images, or sibling archives, in natural order.
pub fn sibling_chapters(path: &Path) -> (Option<PathBuf>, Option<PathBuf>) {
    if sources::parse_path(&path.to_string_lossy()).is_some() {
        return (None, None);
    }
    let Some(parent) = path.parent() else {
        return (None, None);
    };
    let Ok(rd) = fs::read_dir(parent) else {
        return (None, None);
    };
    let mut list: Vec<PathBuf> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            if p.is_dir() {
                fs::read_dir(p).is_ok_and(|mut d| {
                    d.any(|e| e.is_ok_and(|e| is_image(&e.file_name().to_string_lossy())))
                })
            } else {
                is_archive(&p.to_string_lossy())
            }
        })
        .collect();
    list.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    let Some(i) = list.iter().position(|p| p == path) else {
        return (None, None);
    };
    let prev = i.checked_sub(1).map(|j| list[j].clone());
    (prev, list.get(i + 1).cloned())
}

/// Compares strings so that "page2" sorts before "page10".
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut a, mut b) = (a.as_bytes(), b.as_bytes());
    loop {
        match (a.first(), b.first()) {
            (None, None) => return Ordering::Equal,
            (None, Some(_)) => return Ordering::Less,
            (Some(_), None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let na = a.iter().take_while(|c| c.is_ascii_digit()).count();
                let nb = b.iter().take_while(|c| c.is_ascii_digit()).count();
                let (da, db) = (trim_zeros(&a[..na]), trim_zeros(&b[..nb]));
                let ord = da
                    .len()
                    .cmp(&db.len())
                    .then_with(|| da.cmp(db))
                    .then(na.cmp(&nb));
                if ord != Ordering::Equal {
                    return ord;
                }
                a = &a[na..];
                b = &b[nb..];
            }
            (Some(x), Some(y)) => {
                let ord = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
                if ord != Ordering::Equal {
                    return ord;
                }
                a = &a[1..];
                b = &b[1..];
            }
        }
    }
}

fn trim_zeros(d: &[u8]) -> &[u8] {
    let n = d.iter().take_while(|&&c| c == b'0').count();
    &d[n.min(d.len().saturating_sub(1))..]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_images_from_rar4_and_rar5() {
        let mut png = std::io::Cursor::new(Vec::new());
        image::RgbaImage::new(3, 2).write_to(&mut png, image::ImageFormat::Png).unwrap();
        let png = png.into_inner();
        for version in [rars::ArchiveVersion::Rar29, rars::ArchiveVersion::Rar50] {
            let mut b = rars::Builder::new(version);
            b.add_bytes(b"ch/002.png".to_vec(), png.clone(), None, None).unwrap();
            b.add_bytes(b"ch/notes.txt".to_vec(), b"not a page".to_vec(), None, None).unwrap();
            b.add_bytes(b"ch/001.png".to_vec(), png.clone(), None, None).unwrap();
            let path = std::env::temp_dir().join(format!("vertika-rar-test-{}-{version:?}.cbr", std::process::id()));
            std::fs::write(&path, b.to_bytes().unwrap()).unwrap();
            assert!(matches!(archive_kind(&path), ArchiveKind::Rar));
            let pages = unpack_rar(&path).unwrap();
            let _ = std::fs::remove_file(&path);
            let names: Vec<&str> = pages.iter().map(|(n, _)| n.as_str()).collect();
            assert_eq!(names, ["ch/002.png", "ch/001.png"], "{version:?}");
            assert!(pages.iter().all(|(_, b)| *b == png));
        }
    }
    #[test]
    fn one_page_list_fetch_per_chapter() {
        use super::*;
        let a = ListTurn::take("pages:test-a");
        let _other = ListTurn::take("pages:test-b");
        let (tx, rx) = std::sync::mpsc::channel();
        let second = std::thread::spawn(move || {
            let _a = ListTurn::take("pages:test-a");
            tx.send(()).unwrap();
        });
        assert!(rx.recv_timeout(std::time::Duration::from_millis(50)).is_err());
        drop(a);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        second.join().unwrap();
    }

    /// Live: how long an Asura chapter's first page takes to be ready, cold
    /// and got ready before.
    #[test]
    #[ignore]
    fn asura_live_open_times() {
        use super::*;
        let path = PathBuf::from("vertika://asura/series/overgeared/chapter/100");
        for run in ["cold", "ready"] {
            let _foreground = crate::net::Foreground::begin();
            let at = Instant::now();
            let (chapter, _) = Chapter::open_at(&path, 0).unwrap();
            let listed = at.elapsed().as_millis();
            let bytes = chapter.read_page(0).unwrap();
            println!("{run}: page list {listed} ms, first page ({} kB) at {} ms", bytes.len() / 1000, at.elapsed().as_millis());
        }
    }

    /// Live: a Kodoku chapter whose kept page list has links signed long
    /// ago (they last half an hour) still reads, by fetching the list again.
    #[test]
    #[ignore]
    fn expired_links_are_fetched_again() {
        use super::*;
        let path = PathBuf::from("vertika://kodoku/read/reverend-insanity/en/33");
        let list_key = format!("pages:{}", path.to_string_lossy());
        let (source, key) = sources::parse_path(&path.to_string_lossy()).unwrap();
        let refs = source.pages(&key).unwrap();
        let old: Vec<String> = refs
            .iter()
            .map(|r| {
                let (base, query) = r.url.split_once('?').unwrap();
                let query: Vec<String> = query
                    .split('&')
                    .map(|p| if p.starts_with("X-Amz-Date=") { "X-Amz-Date=20200101T000000Z".to_owned() } else { p.to_owned() })
                    .collect();
                format!("{base}?{}", query.join("&"))
            })
            .collect();
        keep_page_list(&list_key, old.iter().zip(&refs).map(|(u, r)| (u.as_str(), r.size)));
        let page = 46;
        cache::remove(&old[page]);
        let (chapter, _) = Chapter::open_at(&path, 0).unwrap();
        assert_eq!(chapter.kind(), "online chapter (kept page list)");
        let bytes = chapter.read_page(page).expect("page 46 after fetching the list again");
        assert!(imagesize::blob_size(&bytes).is_ok());
        // The kept list now holds the fresh links.
        let kept = kept_page_list(&list_key).unwrap();
        assert!(!kept[page].url.contains("X-Amz-Date=2020"));
    }

    /// Opens the archives in `VERTIKA_ARCHIVE_SAMPLES` when it is set: each
    /// holds pages 001..005.png (720 wide, 1510.. tall) and maybe 010.avif.
    #[test]
    fn opens_sample_archives() {
        let Ok(dir) = std::env::var("VERTIKA_ARCHIVE_SAMPLES") else { return };
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if !is_archive(&p.to_string_lossy()) {
                continue;
            }
            let (ch, _) = Chapter::open(&p).unwrap_or_else(|e| panic!("{e}"));
            assert!(ch.pages.len() >= 3, "{}", p.display());
            assert_eq!((ch.pages[0].name.as_str(), ch.pages[0].width, ch.pages[0].height), ("001.png", 720, 1510));
            for i in 0..ch.pages.len() {
                crate::codecs::load(&ch.read_page(i).unwrap()).unwrap();
            }
            eprintln!("{}: {} pages", p.display(), ch.pages.len());
        }
    }

    #[test]
    fn typical_size_skips_banners() {
        let page = |w, h, known| PageInfo { name: String::new(), width: w, height: h, known };
        // A banner second, then regular pages, then unknown ones.
        let pages = [page(800, 1200, true), page(800, 5000, true), page(800, 1200, true), page(1, 1, false)];
        assert_eq!(typical_size(&pages), Some((800, 1200)));
        // One banner and one page: the later one wins.
        assert_eq!(typical_size(&pages[1..3]), Some((800, 1200)));
        assert_eq!(typical_size(&pages[3..]), None);
    }

    #[test]
    fn natural_order() {
        let mut v = vec!["10.jpg", "2.jpg", "1.jpg", "001.jpg", "a11.png", "A2.png"];
        v.sort_by(|a, b| natural_cmp(a, b));
        assert_eq!(
            v,
            ["1.jpg", "001.jpg", "2.jpg", "10.jpg", "A2.png", "a11.png"]
        );
    }

    #[test]
    fn extensions() {
        assert!(is_image("x/Page.JPG") && is_image("a.webp") && !is_image("a.txt"));
        assert!(is_archive("Ch 1.cbz") && is_archive("c.ZIP") && is_archive("c.cbr") && is_archive("c.7z") && !is_archive("c.tar"));
    }
}
