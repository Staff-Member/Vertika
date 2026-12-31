//! Loading a browse result's details while the pointer rests on it, as the
//! sites' own pages do, so that opening it has nothing left to wait for.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::sources::SeriesDetails;

/// How long the pointer rests on a result before its details are asked for:
/// moving across the grid asks for nothing.
pub const DWELL: Duration = Duration::from_millis(150);

/// How long loaded details are used instead of asking the site again.
const FRESH: Duration = Duration::from_secs(120);

/// Results loading at once.
const AT_ONCE: usize = 2;

/// A source's id and a series key.
type Of = (&'static str, String);

#[derive(Default)]
pub struct Preload {
    /// The result under the pointer, since when, and whether it was dealt with.
    hover: Option<(Of, Instant, bool)>,
    loading: HashSet<Of>,
    /// Loading ones that were opened meanwhile.
    wanted: HashSet<Of>,
    ready: HashMap<Of, (Instant, SeriesDetails)>,
}

#[derive(Debug, PartialEq)]
pub enum Hover {
    /// Look again after this long.
    Wait(Duration),
    /// The pointer has rested here: load it, unless it's in the library's
    /// database already (then call `begin`).
    Rested,
    Nothing,
}

impl Preload {
    /// The pointer is on this result.
    pub fn hover(&mut self, source: &'static str, key: &str, now: Instant) -> Hover {
        match &mut self.hover {
            Some((of, since, handled)) if of.0 == source && of.1 == key => {
                let rested = now.saturating_duration_since(*since);
                if *handled {
                    Hover::Nothing
                } else if rested < DWELL {
                    Hover::Wait(DWELL - rested)
                } else if self.loading.len() >= AT_ONCE {
                    Hover::Wait(DWELL)
                } else {
                    *handled = true;
                    Hover::Rested
                }
            }
            _ => {
                self.hover = Some(((source, key.to_owned()), now, false));
                Hover::Wait(DWELL)
            }
        }
    }

    /// Notes that a result's details are being asked for. False if they
    /// already are, or are here.
    pub fn begin(&mut self, source: &'static str, key: &str, now: Instant) -> bool {
        self.ready.retain(|_, (at, _)| now.saturating_duration_since(*at) < FRESH);
        let of = (source, key.to_owned());
        !self.ready.contains_key(&of) && self.loading.insert(of)
    }

    /// Details arrived (`None`: they couldn't be loaded). True if the series
    /// was opened meanwhile, so they are needed now and aren't kept.
    pub fn arrived(&mut self, source: &'static str, key: &str, details: Option<&SeriesDetails>, now: Instant) -> bool {
        let of = (source, key.to_owned());
        self.loading.remove(&of);
        if self.wanted.remove(&of) {
            return true;
        }
        if let Some(d) = details {
            self.ready.insert(of, (now, d.clone()));
        }
        false
    }

    /// The details of a series being opened, if they are here.
    pub fn peek(&self, source: &'static str, key: &str, now: Instant) -> Option<&SeriesDetails> {
        let (at, d) = self.ready.get(&(source, key.to_owned()))?;
        (now.saturating_duration_since(*at) < FRESH).then_some(d)
    }

    /// Takes the details, so that asking again asks the site.
    pub fn take(&mut self, source: &'static str, key: &str, now: Instant) -> Option<SeriesDetails> {
        let (at, d) = self.ready.remove(&(source, key.to_owned()))?;
        (now.saturating_duration_since(at) < FRESH).then_some(d)
    }

    /// Whether the details are on their way; if so, `arrived` will say that
    /// they are needed.
    pub fn want(&mut self, source: &'static str, key: &str) -> bool {
        let of = (source, key.to_owned());
        let coming = self.loading.contains(&of);
        if coming {
            self.wanted.insert(of);
        }
        coming
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::SeriesInfo;

    fn details(key: &str) -> SeriesDetails {
        let series = SeriesInfo { key: key.into(), title: "A".into(), cover: None, description: None, genres: Vec::new(), status: None };
        SeriesDetails { series, chapters: Vec::new() }
    }

    #[test]
    fn loads_only_where_the_pointer_rests() {
        let (mut p, t) = (Preload::default(), Instant::now());
        assert_eq!(p.hover("s", "a", t), Hover::Wait(DWELL));
        assert_eq!(p.hover("s", "b", t + DWELL), Hover::Wait(DWELL));
        assert_eq!(p.hover("s", "b", t + DWELL * 2), Hover::Rested);
        assert_eq!(p.hover("s", "b", t + DWELL * 9), Hover::Nothing);
        assert!(p.begin("s", "b", t) && !p.begin("s", "b", t));
        assert!(p.begin("s", "c", t));
        // Two at once: the next waits for one of them.
        p.hover("s", "d", t);
        assert_eq!(p.hover("s", "d", t + DWELL), Hover::Wait(DWELL));
        p.arrived("s", "c", None, t);
        assert_eq!(p.hover("s", "d", t + DWELL * 2), Hover::Rested);
    }

    #[test]
    fn details_are_used_once_and_only_while_fresh() {
        let (mut p, t) = (Preload::default(), Instant::now());
        p.begin("s", "a", t);
        assert!(!p.arrived("s", "a", Some(&details("a")), t));
        assert!(!p.begin("s", "a", t), "already here");
        assert!(p.peek("s", "a", t).is_some() && p.peek("t", "a", t).is_none());
        assert!(p.take("s", "a", t).is_some());
        assert!(p.take("s", "a", t).is_none());
        p.arrived("s", "a", Some(&details("a")), t);
        assert!(p.peek("s", "a", t + FRESH).is_none() && p.take("s", "a", t + FRESH).is_none());
    }

    #[test]
    fn opening_while_loading_uses_that_answer() {
        let (mut p, t) = (Preload::default(), Instant::now());
        assert!(!p.want("s", "a"));
        p.begin("s", "a", t);
        assert!(p.want("s", "a"));
        assert!(p.arrived("s", "a", Some(&details("a")), t));
        assert!(p.peek("s", "a", t).is_none());
        // A failure is passed on too, and may be tried again.
        p.begin("s", "a", t);
        p.want("s", "a");
        assert!(p.arrived("s", "a", None, t) && p.begin("s", "a", t));
    }
}
