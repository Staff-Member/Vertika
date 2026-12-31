//! Getting online chapters ready before they're clicked: the page list and
//! the first pages on screen go to the cache, as opening the chapter would
//! do, so that opening it has nothing to wait for. The chapters a click is
//! most likely to open (Continue reading, a series' next chapter) are got
//! ready when they're shown, one after the other; any other when the pointer
//! rests on it.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::preload::DWELL;
use crate::db::{ChapterRow, Id};
use crate::source::Chapter;

/// How long a chapter counts as ready. Shorter than page lists are kept.
const READY_FOR: Duration = Duration::from_secs(3600);

/// Chapters under the pointer being got ready at once.
const AT_ONCE: usize = 2;

/// A chapter and the page it opens at.
type Of = (PathBuf, usize);

#[derive(Default)]
pub struct Ahead {
    /// When each chapter was got ready (or tried).
    asked: HashMap<Of, Instant>,
    /// What the pointer rests on, since when, and whether it was dealt with.
    hover: Option<(Id, Instant, bool)>,
    hovered: Arc<Mutex<HashSet<Of>>>,
    queue: Option<Sender<Of>>,
}

impl Ahead {
    /// Whether this one still has to be got ready; it counts as asked for
    /// from now on.
    fn wants(&mut self, of: &Of, now: Instant) -> bool {
        if self.asked.get(of).is_some_and(|t| now.saturating_duration_since(*t) < READY_FOR) {
            return false;
        }
        self.asked.insert(of.clone(), now);
        true
    }

    /// Gets a chapter that is likely to be opened ready, after the ones
    /// asked for before it.
    pub fn likely(&mut self, c: &ChapterRow) {
        let Some(of) = online(c) else { return };
        if !self.wants(&of, Instant::now()) {
            return;
        }
        let queue = self.queue.get_or_insert_with(|| {
            let (tx, rx) = channel::<Of>();
            let _ = std::thread::Builder::new().name("ahead".into()).spawn(move || {
                for of in rx {
                    get_ready(&of);
                }
            });
            tx
        });
        let _ = queue.send(of);
    }

    /// Whether the pointer has just rested long enough on `id` (a chapter,
    /// or a series standing for its next one): true once. `Err` says when to
    /// look again.
    pub fn rested(&mut self, id: Id, now: Instant) -> Result<bool, Duration> {
        match &mut self.hover {
            Some((on, _, true)) if *on == id => Ok(false),
            Some((on, since, handled)) if *on == id => {
                let rested = now.saturating_duration_since(*since);
                if rested < DWELL {
                    return Err(DWELL - rested);
                }
                if self.hovered.lock().unwrap().len() >= AT_ONCE {
                    return Err(DWELL);
                }
                *handled = true;
                Ok(true)
            }
            _ => {
                self.hover = Some((id, now, false));
                Err(DWELL)
            }
        }
    }

    /// Gets the chapter under the pointer ready at once.
    pub fn now(&mut self, c: &ChapterRow) {
        let Some(of) = online(c) else { return };
        if !self.wants(&of, Instant::now()) {
            return;
        }
        let hovered = self.hovered.clone();
        hovered.lock().unwrap().insert(of.clone());
        std::thread::spawn(move || {
            get_ready(&of);
            hovered.lock().unwrap().remove(&of);
        });
    }
}

/// An online chapter's path and the page it opens at.
fn online(c: &ChapterRow) -> Option<Of> {
    let first = crate::app::start_anchor(c, c.page_count.map_or(usize::MAX, |n| n as usize)).0;
    Chapter::is_remote_path(&c.path).then(|| (c.path.clone(), first))
}

/// Opens the chapter as the reader would, which leaves its page list and
/// first pages in the cache. A failure is left for the reader to report.
fn get_ready((path, first): &Of) {
    // As urgent as a click: one made meanwhile waits for this answer.
    let _foreground = crate::net::Foreground::begin();
    if let Err(e) = Chapter::open_at(path, *first) {
        crate::app::trace(format_args!("couldn't get {} ready: {e}", path.display()));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_chapter_is_got_ready_once_an_hour() {
        let (mut a, t) = (Ahead::default(), Instant::now());
        let of = (PathBuf::from("vertika://x/1"), 3);
        assert!(a.wants(&of, t) && !a.wants(&of, t + READY_FOR / 2));
        assert!(a.wants(&(of.0.clone(), 9), t), "opening elsewhere needs other pages");
        assert!(a.wants(&of, t + READY_FOR));
    }

    #[test]
    fn the_pointer_has_to_rest() {
        let (mut a, t) = (Ahead::default(), Instant::now());
        assert_eq!(a.rested(1, t), Err(DWELL));
        assert_eq!(a.rested(2, t + DWELL), Err(DWELL));
        assert_eq!(a.rested(2, t + DWELL * 2), Ok(true));
        assert_eq!(a.rested(2, t + DWELL * 3), Ok(false));
        assert_eq!(a.rested(1, t + DWELL * 4), Err(DWELL));
    }
}
